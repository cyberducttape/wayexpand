# shellcheck shell=sh
# Shared helpers and scenarios for the headless compositor end-to-end
# harnesses (KWin, Sway, Hyprland, COSMIC, labwc, niri, Wayfire, and X11).
#
# Sourced by a session script, which runs inside a private compositor that
# its outer runner (scripts/test-*-e2e.sh) started; never run any of it in a
# real desktop session. Each scenario starts fresh e2e sink windows and a
# production WayExpand daemon. The session selects stdin-simulated or
# input-method-v2 capture, the production output backend, and focus mode. The
# user types through wx-e2e-type, and sinks record exactly what they receive.
#
# The session script must define, before calling run_scenarios:
#   e2e_output_backend      --backend= value for the daemon
# and may set e2e_sink to another sink helper (wx-e2e-x11-sink on X11).
#   e2e_compatibility_mode  [settings] compatibility_mode for the config
#   activate APP_ID         focus the sink window APP_ID
#   route_ready STATUS      true once the daemon status shows its route up
# Call run_backend_conformance_suite with `output` or `input-method` for the
# shared backend behavior contract, then append only route-specific scenarios.
#
# Results go to $E2E_RESULTS, one line per scenario: "<result> <name>
# <detail>", where result is pass, fail, or unverified.

# --- result validation -------------------------------------------------
# The runners source this file with E2E_LIB_RESULTS_ONLY=1 to get only
# e2e_validate_results, which needs none of the session variables below.
#
# A session records every scenario it is about to run in RESULTS.expected
# (run_scenarios) and creates RESULTS.complete only when it exits with
# status 0 (e2e_session_exit). A session that dies part-way, after some
# scenarios passed, must not read as a passing run.
#
# e2e_validate_results RESULTS SESSION_STATUS LOG [ignore-status]
# Returns 0 for a complete run (whatever its scenario outcomes), otherwise
# prints why and the results so far and returns 2. Pass ignore-status when
# SESSION_STATUS is not the session script's own (kwin_wayland's).
e2e_validate_results() {
    v_results=$1
    v_status=$2
    v_log=$3
    v_problem=
    if [ "${4:-}" != ignore-status ] && [ "$v_status" -ne 0 ]; then
        v_problem="the session exited with status $v_status"
    elif [ ! -s "$v_results" ]; then
        v_problem='the session produced no results'
    elif [ ! -e "$v_results.complete" ]; then
        v_problem='the session ended before it finished its scenarios'
    elif [ ! -s "$v_results.expected" ]; then
        # Without the plan there is nothing to check the results against.
        v_problem='the session recorded no planned scenarios'
    else
        # A line whose outcome is not pass, fail or unverified, or that has
        # no name, is malformed: the runners would count it as unverified.
        # If awk itself fails, its empty output must not read as a match.
        if v_mismatch=$(awk '
            FNR == NR { if (!($0 in want)) order[++n] = $0; want[$0]++; next }
            $1 !~ /^(pass|fail|unverified)$/ || $2 == "" {
                printf "malformed result line %d ", FNR
                next
            }
            { got[$2]++ }
            END {
                for (i = 1; i <= n; i++) {
                    name = order[i]
                    if (got[name] != want[name])
                        printf "%s (%d result(s), expected %d) ", name, got[name], want[name]
                }
            }' "$v_results.expected" "$v_results"); then
            [ -z "$v_mismatch" ] || v_problem="scenario results do not match the scenarios run: $v_mismatch"
        else
            v_problem='the scenario results could not be checked (awk failed)'
        fi
    fi
    [ -n "$v_problem" ] || return 0
    printf 'error: incomplete run: %s\n' "$v_problem" >&2
    if [ -s "$v_results" ]; then
        printf '%s\n' 'results recorded before the session ended:' >&2
        cat "$v_results" >&2
    fi
    if [ -s "$v_log" ]; then
        printf 'last lines of %s:\n' "$v_log" >&2
        tail -20 "$v_log" >&2
    fi
    return 2
}

# e2e_require_scenarios RESULTS SUITE [MANIFEST]
# The plan in RESULTS.expected is written by the same session that runs it,
# so a scenario dropped from both the plan and the run would go unnoticed.
# A full default run of SUITE (runner and capture route, such as
# sway-input-method) must also have planned every scenario that the
# independently maintained MANIFEST (scripts/e2e-required-scenarios.txt)
# lists for it. An empty SUITE (named scenarios or a layout run) checks
# nothing; a SUITE with no entries is an error, so a new suite cannot skip
# the check by accident. Returns 0, or prints why and returns 2.
e2e_require_scenarios() {
    r_results=$1
    r_suite=$2
    r_manifest=${3:-$(dirname -- "$0")/e2e-required-scenarios.txt}
    [ -n "$r_suite" ] || return 0
    if [ ! -r "$r_manifest" ]; then
        printf 'error: required-scenario manifest %s is missing\n' "$r_manifest" >&2
        return 2
    fi
    # If awk fails (for example on an unreadable plan), its empty output
    # must not read as "nothing missing".
    r_missing=$(awk -v suite="$r_suite" '
        FNR == NR {
            if ($0 ~ /^[[:space:]]*(#|$)/) next
            if ($1 == suite) { listed++; required[++n] = $2 }
            next
        }
        { planned[$0] = 1 }
        END {
            if (!listed) { print "NO-ENTRIES"; exit }
            for (i = 1; i <= n; i++)
                if (!(required[i] in planned)) printf "%s ", required[i]
        }' "$r_manifest" "$r_results.expected") || {
        printf 'error: required scenarios for suite %s could not be checked (awk failed)\n' "$r_suite" >&2
        return 2
    }
    case "$r_missing" in
        '') return 0 ;;
        NO-ENTRIES)
            printf 'error: %s lists no required scenarios for suite %s\n' "$r_manifest" "$r_suite" >&2
            ;;
        *)
            printf 'error: required scenarios were not run for suite %s: %s\n' "$r_suite" "$r_missing" >&2
            ;;
    esac
    return 2
}

if [ -n "${E2E_LIB_RESULTS_ONLY:-}" ]; then
    return 0
fi

bin=${E2E_BIN:?}
app_bin=${E2E_APP_BIN:-$bin}
work=${E2E_WORK:?}
results=${E2E_RESULTS:?}
scenarios=${E2E_SCENARIOS:-all}
e2e_input_source=${E2E_INPUT_SOURCE:-stdin}
stdin_open=0

export WAYEXPAND_SOCKET="$XDG_RUNTIME_DIR/wayexpand.sock"
# Keep the active configuration under the private runtime directory when the
# installed harness provides one. Retained logs may live in XDG_CACHE_HOME,
# whose ancestors are not necessarily trusted for the daemon's config policy.
export WAYEXPAND_CONFIG="${E2E_CONFIG:-$work/expansions.toml}"

sink_pids=
daemon_pid=
case_dir=
typist_session_pid=

log() {
    printf '%s\n' "$*" >>"$work/session.log"
}

# --- helpers ------------------------------------------------------------

wait_until() {
    # wait_until TENTHS COMMAND...: retry COMMAND every 0.1 s.
    tries=$1
    shift
    while [ "$tries" -gt 0 ]; do
        if "$@"; then
            return 0
        fi
        sleep 0.1
        tries=$((tries - 1))
    done
    return 1
}

sink_field() {
    jq -r ".$2" "$case_dir/$1.json" 2>/dev/null
}

sink_text_is() {
    [ "$(sink_field "$1" text)" = "$2" ]
}

sink_keys_released() {
    jq -e '.held_keys == []' "$case_dir/$1.json" >/dev/null 2>&1
}

sink_text_starts_with() {
    jq -e --arg prefix "$2" '(.text | type == "string") and (.text | startswith($prefix))' \
        "$case_dir/$1.json" >/dev/null 2>&1
}

sink_text_contains() {
    jq -e --arg needle "$2" '(.text | type == "string") and (.text | contains($needle))' \
        "$case_dir/$1.json" >/dev/null 2>&1
}

sink_cursor_is() {
    [ "$(sink_field "$1" cursor)" = "$2" ]
}

sink_focused() {
    [ "$(sink_field "$1" focused)" = true ]
}

focused_app_is() {
    "$app_bin/wayexpand" debug --focused-app-id --json 2>/dev/null |
        jq -e --arg app "$1" '.focused_app_id == $app and .window_tracker_connected == true' \
            >/dev/null 2>&1
}

focused_app_unavailable() {
    "$app_bin/wayexpand" debug --focused-app-id --json 2>/dev/null |
        jq -e '.focused_app_id == null and .window_tracker_connected == true' \
            >/dev/null 2>&1
}

hyprland_can_classify_layer_interactivity() {
    [ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] || return 1
    case "$(hyprctl repl "return (function() for _, layer in ipairs(hl.get_layers()) do if layer.mapped and layer.keyboard_interactivity ~= 0 then return 'interactive' end end return 'no-layers' end)()" 2>/dev/null)" in
        interactive | no-layers) return 0 ;;
        *) return 1 ;;
    esac
}

start_layer_surface() {
    mode=$1
    layer_log="$case_dir/layer-$mode.log"
    "$bin/wx-e2e-layer-surface" "$mode" >"$layer_log" 2>&1 &
    layer_pid=$!
    sink_pids="$sink_pids $layer_pid"
    wait_until 50 grep -q '^ready$' "$layer_log"
}

stop_layer_surface() {
    kill "$layer_pid" 2>/dev/null || true
    wait "$layer_pid" 2>/dev/null || true
    remaining_pids=
    for pid in $sink_pids; do
        [ "$pid" = "$layer_pid" ] || remaining_pids="$remaining_pids $pid"
    done
    sink_pids=$remaining_pids
    layer_pid=
}

sink_text_input_active() {
    [ "$(sink_field "$1" text_input_active)" = true ]
}

browser_title_is() {
    if [ -n "${browser_profile:-}" ] &&
        [ -r "$browser_profile/DevToolsActivePort" ]; then
        python3 - "$browser_profile" "$1" <<'PY'
import json
import sys
import urllib.request
from pathlib import Path

profile = Path(sys.argv[1])
expected_title = sys.argv[2]
try:
    port = int((profile / "DevToolsActivePort").read_text().splitlines()[0])
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=1) as response:
        targets = json.load(response)
except (OSError, ValueError, IndexError, json.JSONDecodeError):
    raise SystemExit(1)
raise SystemExit(0 if any(target.get("title") == expected_title for target in targets) else 1)
PY
        return $?
    fi
    command -v wmctrl >/dev/null 2>&1 || return 1
    wmctrl -l 2>/dev/null | grep -Fq -- "$1"
}

# Print the controlled test page's published state (see browser.html in
# scenario_browser_expansion_does_not_paste_stale_clipboard) as JSON.
browser_page_state() {
    [ -n "${browser_profile:-}" ] && [ -r "$browser_profile/DevToolsActivePort" ] || return 1
    python3 - "$browser_profile" <<'PY'
import json
import sys
import urllib.parse
import urllib.request
from pathlib import Path

profile = Path(sys.argv[1])
try:
    port = int((profile / "DevToolsActivePort").read_text().splitlines()[0])
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=1) as response:
        targets = json.load(response)
except (OSError, ValueError, IndexError, json.JSONDecodeError):
    raise SystemExit(1)
for target in targets:
    url = target.get("url", "")
    if target.get("type") == "page" and url.startswith("file://") and "#" in url:
        try:
            state = json.loads(urllib.parse.unquote(url.split("#", 1)[1]))
        except json.JSONDecodeError:
            continue
        print(json.dumps(state))
        raise SystemExit(0)
raise SystemExit(1)
PY
}

# The page has focus, its short field is the focused element, and it is
# still empty: the precondition for typing the short trigger.
browser_short_field_ready() {
    state=$(browser_page_state) || return 1
    printf '%s' "$state" | python3 -c '
import json, sys
state = json.load(sys.stdin)
ready = state.get("documentFocused") and state.get("focused") == "short" and state.get("short") == ""
raise SystemExit(0 if ready else 1)'
}

# Save the page state for the artifact and print a one-line summary.
browser_page_diagnosis() {
    state=$(browser_page_state) || {
        printf 'page state unavailable'
        return 0
    }
    printf '%s\n' "$state" >"$case_dir/browser-page-state.json"
    printf '%s' "$state" | python3 -c '
import json, sys
state = json.load(sys.stdin)
events = state.get("events", [])
inputs = [event for event in events if event[1] in ("beforeinput", "input", "paste")]
keys = sum(1 for event in events if event[1] == "keydown")
print(
    "page focused=%s element=%s short=%r keydowns=%d input_events=%d last=%s"
    % (
        state.get("documentFocused"),
        state.get("focused"),
        state.get("short"),
        keys,
        len(inputs),
        events[-1][1:4] if events else None,
    ),
    end="",
)'
}

terminal_paste_count_at_least() {
    status=$(daemon_status 2>/dev/null || true)
    pasted=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_total=//p')
    [ "${pasted:-0}" -ge "$1" ]
}

activate_caption() {
    focus_check=${2:-focused_app_known}
    script="$case_dir/activate-caption.js"
    cat >"$script" <<EOF
const target = workspace.windowList().filter((window) => window.caption.includes("$1")).pop();
if (target) {
    if (typeof target.activate === "function") target.activate();
    workspace.activeWindow = target;
}
EOF
    attempt=0
    while [ "$attempt" -lt 20 ]; do
        activate_seq=$((${activate_seq:-0} + 1))
        plugin="wx-e2e-caption-$$-$activate_seq"
        id=$(gdbus call --session --dest org.kde.KWin --object-path /Scripting \
            --method org.kde.kwin.Scripting.loadScript "$script" "$plugin" 2>>"$case_dir/kwin-script.log" |
            sed -n 's/^(\([0-9-]*\),)$/\1/p')
        [ -n "$id" ] && [ "$id" -ge 0 ] || return 1
        gdbus call --session --dest org.kde.KWin --object-path /Scripting \
            --method org.kde.kwin.Scripting.start >/dev/null 2>>"$case_dir/kwin-script.log" || return 1
        gdbus call --session --dest org.kde.KWin --object-path /Scripting \
            --method org.kde.kwin.Scripting.unloadScript "$plugin" >/dev/null \
            2>>"$case_dir/kwin-script.log" || return 1
        wait_until 5 "$focus_check" && return 0
        attempt=$((attempt + 1))
        sleep 0.1
    done
    printf 'KWin did not expose a focused tracked window after 20 activation attempts'
    return 1
}

activate_browser_window() {
    script="$case_dir/activate-browser.js"
    cat >"$script" <<'EOF'
var windows = [];
var target = null;
var activationTimer = null;
var activationAttempts = 0;
var mappedLogged = false;
// Stage lines go to the compositor log (kwin_scripting debug output) so a
// failure can be split into: browser never mapped, mapped but KWin would
// not activate it, or active in KWin but not seen by the daemon's tracker.
function describe(window) {
    return window ? {
        caption: window.caption || "",
        resourceClass: window.resourceClass || "",
        resourceName: window.resourceName || "",
        desktopFileName: window.desktopFileName || "",
        pid: window.pid || 0,
        active: window.active === true,
        minimized: window.minimized === true,
        normalWindow: window.normalWindow === true,
        wantsInput: window.wantsInput === true,
    } : null;
}
function stage(name, extra) {
    var record = { stage: name, attempts: activationAttempts,
        target: describe(target), activeWindow: describe(workspace.activeWindow) };
    for (var key in (extra || {})) record[key] = extra[key];
    print("WX-BROWSER-STAGE " + JSON.stringify(record));
}
function activateBrowserTarget() {
    windows = workspace.windowList();
    target = windows.filter((window) =>
        /chrome|chromium/i.test(`${window.resourceClass || ""} ${window.desktopFileName || ""}`)
        || /^WX-(READY|SHORT-|MULTILINE-)/.test(window.caption || "")
    ).pop();
    if (target && !mappedLogged) {
        mappedLogged = true;
        stage("mapped");
    }
    if (target && target.active === true) {
        if (activationTimer) activationTimer.stop();
        stage("active");
        console.log("WayExpand browser activation result", JSON.stringify({
            found: true,
            caption: target.caption,
            active: true,
            attempts: activationAttempts,
            activeCaption: workspace.activeWindow ? workspace.activeWindow.caption : "",
        }));
        return;
    }
    activationAttempts += 1;
    if (target) {
        if (typeof target.activate === "function") target.activate();
        workspace.activeWindow = target;
    }
    // Every 0.5 s: the shell side waits only 2 s before unloading this
    // script, so sparser records could leave a failure with none at all.
    if (activationAttempts % 5 === 0) stage(target ? "activation-pending" : "not-mapped");
    if (activationAttempts >= 200) {
        if (activationTimer) activationTimer.stop();
        stage(target ? "activation-refused" : "never-mapped", {
            windows: windows.map(describe),
        });
        console.log("WayExpand browser activation result", JSON.stringify({
            found: !!target,
            caption: target ? target.caption : "",
            active: target ? target.active === true : false,
            attempts: activationAttempts,
            activeCaption: workspace.activeWindow ? workspace.activeWindow.caption : "",
            captions: windows.map((window) => window.caption),
        }));
    }
}
// Proves the script ran, and shows every window KWin knows at the start.
stage("started", { windows: workspace.windowList().map(describe) });
if (typeof QTimer !== "undefined") {
    activationTimer = new QTimer();
    activationTimer.interval = 100;
    activationTimer.timeout.connect(activateBrowserTarget);
    activationTimer.start();
}
activateBrowserTarget();
EOF
    activate_seq=$((${activate_seq:-0} + 1))
    plugin="wx-e2e-browser-$$-$activate_seq"
    id=$(gdbus call --session --dest org.kde.KWin --object-path /Scripting \
        --method org.kde.kwin.Scripting.loadScript "$script" "$plugin" 2>>"$case_dir/kwin-script.log" |
        sed -n 's/^(\([0-9-]*\),)$/\1/p')
    [ -n "$id" ] && [ "$id" -ge 0 ] || return 1
    gdbus call --session --dest org.kde.KWin --object-path /Scripting \
        --method org.kde.kwin.Scripting.start >/dev/null 2>>"$case_dir/kwin-script.log" || return 1
    # The script itself gives up after 200 attempts (20 s). On GPU-less CI
    # runners Chromium can take seconds to map its window after the page has
    # loaded, so a shorter wait here failed before KWin ever listed it. The
    # stage records keep how long mapping and activation took.
    if wait_until 200 browser_is_focused; then
        gdbus call --session --dest org.kde.KWin --object-path /Scripting \
            --method org.kde.kwin.Scripting.unloadScript "$plugin" >/dev/null \
            2>>"$case_dir/kwin-script.log" || return 1
        browser_compositor_stage >"$case_dir/browser-stage-summary.log"
        return 0
    fi
    gdbus call --session --dest org.kde.KWin --object-path /Scripting \
        --method org.kde.kwin.Scripting.unloadScript "$plugin" >/dev/null \
        2>>"$case_dir/kwin-script.log" || return 1
    kwin_window_snapshot
    printf 'KWin did not expose a focused browser client after bounded activation retries; '
    printf 'compositor stage: %s; ' "$(browser_compositor_stage)"
    "$app_bin/wayexpand" debug --focused-app-id --json 2>/dev/null |
        tee "$case_dir/focus-debug.log" | tr '\n' ' '
    return 1
}

# The activation script's last stage record, from the compositor log. This is
# KWin's own view (window mapped, activated), independent of the daemon's
# focus tracker, which `focus-debug.log` records.
# kwin_window_snapshot: record KWin's window list now, as a
# "post-timeout" stage, after the activation script was unloaded.
kwin_window_snapshot() {
    snapshot_script="$case_dir/kwin-window-snapshot.js"
    cat >"$snapshot_script" <<'EOF'
print("WX-BROWSER-STAGE " + JSON.stringify({
    stage: "post-timeout",
    activeWindow: workspace.activeWindow ? {
        caption: workspace.activeWindow.caption || "",
        resourceClass: workspace.activeWindow.resourceClass || "",
    } : null,
    windows: workspace.windowList().map((window) => ({
        caption: window.caption || "",
        resourceClass: window.resourceClass || "",
        desktopFileName: window.desktopFileName || "",
        pid: window.pid || 0,
        active: window.active === true,
        minimized: window.minimized === true,
        normalWindow: window.normalWindow === true,
        wantsInput: window.wantsInput === true,
    })),
}));
EOF
    snapshot_seq=$((${snapshot_seq:-0} + 1))
    snapshot_plugin="wx-e2e-window-snapshot-$$-$snapshot_seq"
    gdbus call --session --dest org.kde.KWin --object-path /Scripting \
        --method org.kde.kwin.Scripting.loadScript "$snapshot_script" "$snapshot_plugin" \
        >/dev/null 2>>"$case_dir/kwin-script.log" || return 0
    gdbus call --session --dest org.kde.KWin --object-path /Scripting \
        --method org.kde.kwin.Scripting.start >/dev/null 2>>"$case_dir/kwin-script.log"
    wait_until 10 grep -aq 'WX-BROWSER-STAGE {"stage":"post-timeout"' "$work/kwin.log"
    gdbus call --session --dest org.kde.KWin --object-path /Scripting \
        --method org.kde.kwin.Scripting.unloadScript "$snapshot_plugin" \
        >/dev/null 2>>"$case_dir/kwin-script.log"
    return 0
}

browser_compositor_stage() {
    grep -a 'WX-BROWSER-STAGE ' "$work/kwin.log" 2>/dev/null |
        sed 's/.*WX-BROWSER-STAGE //' >"$case_dir/browser-stages.log"
    last=$(tail -n 1 "$case_dir/browser-stages.log")
    if [ -z "$last" ]; then
        printf 'unrecorded (no WX-BROWSER-STAGE lines in the compositor log)'
        return 0
    fi
    if printf '%s' "$last" | jq -e '.stage == "post-timeout"' >/dev/null 2>&1; then
        printf 'activation stages: %s; windows after timeout: ' \
            "$(sed -n '$!p' "$case_dir/browser-stages.log" | jq -r '.stage' 2>/dev/null | uniq -c | awk '{printf "%s%s×%s", sep, $2, $1; sep=","}')"
        printf '%s' "$last" | jq -c '{active: .activeWindow, windows: [.windows[] | {caption, resourceClass, desktopFileName, active, normalWindow, wantsInput}]}' 2>/dev/null ||
            printf '%s' "$last" | cut -c 1-400
        return 0
    fi
    printf '%s' "$last" | jq -c '{stage, attempts, target: (.target // null | if . then {caption, resourceClass, desktopFileName, active} else null end), activeWindow: (.activeWindow // null | if . then {caption, resourceClass} else null end)}' 2>/dev/null ||
        printf '%s' "$last" | cut -c 1-400
}

focused_app_known() {
    "$app_bin/wayexpand" debug --focused-app-id --json 2>/dev/null |
        jq -e '.focused_app_id != null and .window_tracker_connected == true' \
            >/dev/null 2>&1
}

browser_is_focused() {
    # Keep the daemon tracker's timeline next to the compositor's stage log.
    "$app_bin/wayexpand" debug --focused-app-id --json 2>/dev/null |
        tee -a "$case_dir/browser-tracker.log" |
        jq -e '[.focused_process_name, .focused_process_executable, .focused_app_id]
            | map(select(type == "string")) | join(" ") | test("chrome|chromium"; "i")' \
            >/dev/null 2>&1
}

matcher_progress_detail() {
    status=$(daemon_status 2>/dev/null || true)
    printf '%s' "$status" | awk -F= '
        $1 == "input_events_total" || $1 == "matches_found_total" ||
        $1 == "expansion_attempts_total" || $1 == "expansions_rejected_total" ||
        $1 == "input_connection_state" { printf "%s=%s ", $1, $2 }
    '
}

start_sink() {
    # The lifecycle soak closes and reopens these sinks in the same case
    # directory. Remove the previous instance's state before launching so the
    # readiness wait below cannot pass on stale JSON before the new window
    # exists.
    rm -f "$case_dir/$1.json"
    if [ "$e2e_input_source" = input-method ]; then
        "$bin/wx-e2e-sink" "$1" "$case_dir/$1.json" --text-input >>"$case_dir/$1.log" 2>&1 &
    else
        "$bin/${e2e_sink:-wx-e2e-sink}" "$1" "$case_dir/$1.json" >>"$case_dir/$1.log" 2>&1 &
    fi
    sink_pids="$sink_pids $!"
    eval "pid_$(printf '%s' "$1" | tr -c 'a-z0-9\n' _)=$!"
    wait_until 50 test -s "$case_dir/$1.json"
}

start_password_sink() {
    "$bin/wx-e2e-sink" "$1" "$case_dir/$1.json" --password \
        >>"$case_dir/$1.log" 2>&1 &
    sink_pids="$sink_pids $!"
    eval "pid_$(printf '%s' "$1" | tr -c 'a-z0-9\n' _)=$!"
    wait_until 50 test -s "$case_dir/$1.json"
}

start_pin_sink() {
    "$bin/wx-e2e-sink" "$1" "$case_dir/$1.json" --pin \
        >>"$case_dir/$1.log" 2>&1 &
    sink_pids="$sink_pids $!"
    eval "pid_$(printf '%s' "$1" | tr -c 'a-z0-9\n' _)=$!"
    wait_until 50 test -s "$case_dir/$1.json"
}

sink_pid() {
    eval "printf '%s' \"\$pid_$(printf '%s' "$1" | tr -c 'a-z0-9\n' _)\""
}

# Type as the user into the focused window, and wait until $1 shows $2.
user_types() {
    sink=$1
    expected=$2
    text=$3
    if [ "$e2e_input_source" = input-method ]; then
        # A ready daemon does not imply the field has entered text-input-v3.
        # Compositors may focus the surface before activating its input
        # method; typing during that gap bypasses capture.
        wait_until 50 sink_text_input_active "$sink" || return 1
        "$bin/wx-e2e-type" keys "$text" >>"$case_dir/type.log" 2>&1
    else
        "$bin/wx-e2e-type" text "$text" >>"$case_dir/type.log" 2>&1 &&
            wait_until 30 sink_text_is "$sink" "$expected"
    fi
}

daemon_status() {
    "$app_bin/wayexpand" status 2>/dev/null
}

output_interruption_reported() {
    status=$(daemon_status) || return 1
    case "$status" in
        *"output_uncertain_total="[1-9]*) return 0 ;;
        *) return 1 ;;
    esac
}

expansion_rejection_reported() {
    status=$(daemon_status) || return 1
    rejected=$(printf '%s\n' "$status" | sed -n 's/^expansions_rejected_total=//p')
    [ "${rejected:-0}" -gt 0 ]
}

daemon_ready() {
    status=$(daemon_status) || return 1
    route_ready "$status"
}

terminal_paste_active() {
    status=$(daemon_status) || return 1
    printf '%s\n' "$status" | grep -Fxq 'terminal_paste=multiline' &&
        printf '%s\n' "$status" | grep -Fxq 'terminal_paste_destination=listed_terminal'
}

write_config() {
    umask 077
    {
        printf '%s\n' '[settings]' "compatibility_mode = \"${e2e_compatibility_mode:?}\"" ''
        if [ -n "${e2e_keystroke_max_chars:-}" ]; then
            printf 'keystroke_max_chars = %s\n' "$e2e_keystroke_max_chars"
        fi
        if [ -n "${e2e_extra_settings:-}" ]; then
            printf '%s\n' "$e2e_extra_settings"
        fi
        cat
    } >"$WAYEXPAND_CONFIG.tmp"
    mv "$WAYEXPAND_CONFIG.tmp" "$WAYEXPAND_CONFIG"
}

start_daemon() {
    if [ "$e2e_input_source" = stdin ]; then
        rm -f "$case_dir/stdin"
        mkfifo -m 600 "$case_dir/stdin"
        # The daemon's own info lines (refusals, route and paste stages) are
        # what explain a failed case afterwards; a runner's quieter RUST_LOG
        # still applies to everything else.
        RUST_LOG="${RUST_LOG:-info},wayexpand_daemon=info" \
            "$app_bin/wayexpand-daemon" --source=stdin --backend="${e2e_output_backend:?}" \
            <"$case_dir/stdin" >>"$case_dir/daemon.log" 2>&1 &
        daemon_pid=$!
        exec 3>"$case_dir/stdin"
        stdin_open=1
    else
        # The input method's debug lines mark each keyboard grab; see
        # input_method_grabs.
        RUST_LOG="${RUST_LOG:-info},wayexpand_daemon=info,wayexpand_backend_input_method=debug" \
            "$app_bin/wayexpand-daemon" --source=input-method \
            >>"$case_dir/daemon.log" 2>&1 &
        daemon_pid=$!
    fi
    if ! wait_until 100 daemon_ready; then
        status=$(daemon_status | tr '\n' ' ' | cut -c 1-512)
        [ -n "$status" ] || status=unavailable
        reason='daemon did not report a ready route'
        if [ "$e2e_input_source" = input-method ] &&
            grep -q 'input-method-v2 manager and seat probe failed' "$case_dir/daemon.log"; then
            reason='compositor input-method-v2 manager/seat probe unavailable'
        fi
        log "daemon never became ready: $status"
        printf 'daemon readiness timed out: %s; status=%s\n' "$reason" "$status"
        return 1
    fi
    daemon_status >"$work/runtime-status"
}

stop_daemon() {
    if [ "$stdin_open" -eq 1 ]; then
        exec 3>&-
        stdin_open=0
    fi
    if [ -n "$daemon_pid" ]; then
        kill "$daemon_pid" 2>/dev/null || true
        wait "$daemon_pid" 2>/dev/null || true
    fi
    daemon_pid=
}

# What the daemon's capture would have seen: one stdin line.
daemon_sees() {
    if [ "$e2e_input_source" = stdin ]; then
        printf '%s\n' "$1" >&3
    fi
}

# Keyboard grabs the input method has requested and flushed to the
# compositor, one per activation. Keys typed before a new activation's grab
# go straight to the focused client and bypass capture.
input_method_grabs() {
    grabs=$(grep -c 'input_method_grab_requested' "$case_dir/daemon.log" 2>/dev/null) || true
    printf '%s\n' "${grabs:-0}"
}

input_method_grabs_exceed() {
    [ "$(input_method_grabs)" -gt "$1" ]
}

# await_input_method_grab GRABS_BEFORE SINK: on the input method route, wait
# until a keyboard grab newer than GRABS_BEFORE exists, so keys typed next in
# SINK reach the input method and not the field directly. Nothing to wait for
# on other routes.
await_input_method_grab() {
    [ "$e2e_input_source" = input-method ] || return 0
    wait_until 30 input_method_grabs_exceed "$1" && return 0
    printf 'the input method never grabbed the keyboard for %s; ' "$2"
    describe "$2"
    return 1
}

daemon_alive() {
    [ -n "$daemon_pid" ] && kill -0 "$daemon_pid" 2>/dev/null
}

begin_case() {
    case_dir="$work/$1"
    mkdir -m 700 "$case_dir"
    sink_pids=
    typist_session_pid=
}

end_case() {
    stop_daemon
    unset WAYEXPAND_FORM_HELPER
    if [ -n "$typist_session_pid" ]; then
        exec 3>&-
        kill "$typist_session_pid" 2>/dev/null || true
        wait "$typist_session_pid" 2>/dev/null || true
        typist_session_pid=
    fi
    for pid in $sink_pids; do
        kill "$pid" 2>/dev/null || true
    done
    for pid in $sink_pids; do
        wait "$pid" 2>/dev/null || true
    done
    sink_pids=
}

start_typist_session() {
    fifo="$case_dir/typist.fifo"
    mkfifo "$fifo"
    # Opening both ends avoids blocking before the reader process starts. The
    # reader keeps one injector connection alive for all commands in a case.
    exec 3<>"$fifo"
    (
        exec 3>&-
        "$bin/wx-e2e-type" session <"$fifo" >>"$case_dir/type.log" 2>&1
    ) &
    typist_session_pid=$!
    sink_pids="$sink_pids $typist_session_pid"
}

typist_session_command() {
    printf '%s\n' "$*" >&3
}

stop_typist_session() {
    [ -n "$typist_session_pid" ] || return 0
    exec 3>&-
    if wait "$typist_session_pid"; then
        status=0
    else
        status=$?
    fi
    typist_session_pid=
    return "$status"
}

# Expand TRIGGER in the focused SINK: the user types it, the daemon sees it.
expand_in() {
    sink=$1
    before=$2
    trigger=$3
    user_types "$sink" "$before$trigger" "$trigger" || return 1
    daemon_sees "$trigger"
}

describe() {
    printf 'text=%s cursor=%s' "$(sink_field "$1" text | sed -n l | tr -d '\n')" "$(sink_field "$1" cursor)"
}

# --- scenarios ----------------------------------------------------------
# Each prints a detail line and returns 0 (pass), 1 (fail) or 2 (unverified).

scenario_expansion_replaces_trigger() {
    write_config <<'EOF'
[[expansion]]
trigger = ";s"
replacement = "Thanks"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";s" || return 2
    wait_until 30 sink_text_is e2e-a "Thanks"
    result=$?
    describe e2e-a
    return "$result"
}

scenario_consecutive_expansions() {
    write_config <<'EOF'
[[expansion]]
trigger = ";a"
replacement = "alpha"

[[expansion]]
trigger = ";b"
replacement = "bravo"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";a" || return 2
    wait_until 30 sink_text_is e2e-a "alpha" || {
        describe e2e-a
        return 1
    }
    expand_in e2e-a "alpha" ";b" || return 2
    wait_until 30 sink_text_is e2e-a "alphabravo"
    result=$?
    describe e2e-a
    return "$result"
}

scenario_long_replacement() {
    replacement='WayExpand reliably handles longer replacements when the selected route and configured output limit allow them.'
    write_config <<EOF
[[expansion]]
trigger = ";long"
replacement = "$replacement"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";long" || return 2
    wait_until 50 sink_text_is e2e-a "$replacement" || {
        describe e2e-a
        return 1
    }
    describe e2e-a
}

scenario_synthetic_output_is_not_rematched() {
    [ "$e2e_input_source" != stdin ] || {
        printf 'capture is stdin-simulated; synthetic output cannot re-enter this capture path'
        return 2
    }
    write_config <<'EOF'
[[expansion]]
trigger = ";a"
replacement = ";b"

[[expansion]]
trigger = ";b"
replacement = "incorrect-recursive-expansion"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";a" || return 2
    wait_until 30 sink_text_is e2e-a ";b" || {
        describe e2e-a
        return 1
    }
    # Give queued synthetic events time to reach the capture path. A second
    # expansion here would prove output was reintroduced as ordinary input.
    sleep 0.5
    if ! sink_text_is e2e-a ";b"; then
        describe e2e-a
        return 1
    fi
    printf 'replacement was delivered once without recursive matching'
}

scenario_batched_stdin_lines_are_not_quarantined() {
    # The stdin reader reads ahead. A line that was already queued before the
    # previous one started is not typing during output and must still expand.
    [ "$e2e_input_source" = stdin ] || {
        printf 'stdin-only scenario'
        return 2
    }
    write_config <<'EOF'
[[expansion]]
trigger = ";s"
replacement = "Thanks"
EOF
    start_input_method_case start_sink || return 2
    user_types e2e-a "x;s" "x;s" || return 2
    printf '%s\n%s\n' "x" ";s" >&3
    wait_until 50 sink_text_is e2e-a "xThanks"
    result=$?
    describe e2e-a
    return "$result"
}

file_has_at_least() {
    [ "$(wc -c <"$1")" -ge "$2" ]
}

terminal_paste_output_timeout() {
    out=$1
    expected_bytes=$2
    status=$3
    observed_bytes=$(wc -c <"$out")
    prefix_hex=$(od -An -tx1 -N 48 "$out" | tr '\n' ' ')
    paste_mode=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste=//p')
    pasted=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_total=//p')
    unread=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_unread_total=//p')
    failure=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_last_failure=//p')
    stage=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_last_stage=//p')
    matches=$(printf '%s\n' "$status" | sed -n 's/^matches_found_total=//p')
    attempts=$(printf '%s\n' "$status" | sed -n 's/^expansion_attempts_total=//p')
    refused=$(printf '%s\n' "$status" | sed -n 's/^output_refused_total=//p')
    printf 'terminal output timed out: expected_at_least=%s got=%s bytes (paste_mode=%s pasted=%s unread=%s stage=%s failure=%s matches=%s attempts=%s refused=%s prefix_hex=%s)' \
        "$expected_bytes" "$observed_bytes" "${paste_mode:-unknown}" \
        "${pasted:-unknown}" "${unread:-unknown}" "${stage:-unknown}" "${failure:-none}" \
        "${matches:-unknown}" "${attempts:-unknown}" "${refused:-unknown}" \
        "${prefix_hex:-empty}"
}

scenario_terminal_paste_multiline() {
    # Opt-in: needs Konsole. A multi-line replacement in a listed terminal
    # arrives through the clipboard and Ctrl+Shift+V, byte for byte, and the
    # previous clipboard text is restored afterwards.
    if ! command -v konsole >/dev/null 2>&1 || ! command -v wl-copy >/dev/null 2>&1; then
        printf 'konsole or wl-copy is not installed'
        return 2
    fi
    e2e_extra_settings='terminal_apps = ["org.kde.konsole"]
terminal_paste = "multiline"'
    write_config <<'EOF'
[[expansion]]
trigger = ";ml"
replacement = "first line\nsecond line ünïcode"
EOF
    e2e_extra_settings=''
    out="$case_dir/terminal.bin"
    : >"$out"
    recorder="$case_dir/record.sh"
    printf '#!/bin/sh\nstty -icanon -echo min 1\nexec cat > "%s"\n' "$out" >"$recorder"
    chmod +x "$recorder"
    QT_QPA_PLATFORM=wayland konsole --nofork --separate -e "$recorder" \
        >>"$case_dir/konsole.log" 2>&1 &
    konsole_pid=$!
    sink_pids="$sink_pids $konsole_pid"
    sleep 4
    kill -0 "$konsole_pid" 2>/dev/null || {
        printf 'Konsole did not start: %s' "$(tail -n 1 "$case_dir/konsole.log" | cut -c 1-200)"
        return 2
    }
    seed_session_clipboard 'keep-me' || {
        printf 'could not seed the session clipboard'
        return 2
    }
    # activate() confirms focus through the test sink, which Konsole is
    # not; Konsole is the only window, so its focus is best effort here.
    activate org.kde.konsole || :
    start_daemon || return 2
    if ! wait_until 50 terminal_paste_active; then
        status=$(daemon_status 2>/dev/null || true)
        printf '%s\n' "$status" >"$case_dir/status-before-input.txt"
        printf 'WayExpand did not confirm Konsole paste mode before input'
        return 2
    fi
    "$bin/wx-e2e-type" text ";ml" >>"$case_dir/type.log" 2>&1 || return 2
    sleep 0.3
    daemon_sees ";ml" || {
        printf 'could not deliver the trigger to the simulated capture source'
        return 2
    }
    expected="first line
second line ünïcode"
    # Trigger, three DEL bytes erasing it, then the pasted text.
    expected_len=$(( $(printf '%s' "$expected" | wc -c) + 6 ))
    if ! wait_until 50 file_has_at_least "$out" "$expected_len"; then
        status=$(daemon_status 2>/dev/null || true)
        printf '%s\n' "$status" >"$case_dir/status-after-input.txt"
        terminal_paste_output_timeout "$out" "$expected_len" "$status"
        return 1
    fi
    sleep 0.5
    tail -c +7 "$out" >"$case_dir/got.txt"
    printf '%s' "$expected" >"$case_dir/expected.txt"
    status=$(daemon_status 2>/dev/null || true)
    printf '%s\n' "$status" >"$case_dir/status-after-input.txt"
    if ! cmp -s "$case_dir/expected.txt" "$case_dir/got.txt"; then
        paste_mode=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste=//p')
        pasted=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_total=//p')
        fallbacks=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_fallbacks_total=//p')
        unread=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_unread_total=//p')
        printf 'pasted bytes differ: expected=%s got=%s (paste_mode=%s pasted=%s fallbacks=%s unread=%s)' \
            "$(wc -c <"$case_dir/expected.txt")" "$(wc -c <"$case_dir/got.txt")" \
            "${paste_mode:-unknown}" "${pasted:-unknown}" "${fallbacks:-unknown}" "${unread:-unknown}"
        return 1
    fi
    wait_until 30 session_clipboard_is "keep-me" || {
        printf 'the previous clipboard text was not restored'
        return 1
    }
    printf 'pasted=%s bytes; clipboard restored' "$(wc -c <"$case_dir/got.txt")"
}

# The MIME types of the session clipboard, one per line. Read over
# ext-data-control when the helper is built: wl-paste 2.2 does not use that
# protocol, and on KWin it maps a toplevel window to read the clipboard,
# which takes keyboard focus from the window a scenario is about to type
# into (and makes the daemon see a different destination).
session_clipboard_types() {
    if [ -x "$bin/wx-e2e-secret-clip" ]; then
        clip_status=0
        "$bin/wx-e2e-secret-clip" --list-types 2>>"$case_dir/clipboard.log" || clip_status=$?
        [ "$clip_status" -eq 3 ] && clipboard_fallback_allowed || return "$clip_status"
    fi
    wl-paste --list-types 2>/dev/null
}

# Whether wl-clipboard (wl-paste, wl-copy) may stand in for the
# focus-preserving helpers: only when they are not built, or reported (exit
# status 3) that the compositor lacks ext-data-control, and never in a suite
# that requires it (E2E_REQUIRE_DATA_CONTROL=1, as on KWin, where
# wl-clipboard maps a window and moves keyboard focus). A transient helper
# failure is never a reason to fall back: the caller retries or fails.
clipboard_fallback_allowed() {
    if [ "${E2E_REQUIRE_DATA_CONTROL:-0}" = 1 ]; then
        printf 'the compositor lacks ext-data-control, which this suite requires; not falling back to wl-clipboard\n' \
            >>"$case_dir/clipboard.log"
        return 1
    fi
}

session_clipboard_types_include() {
    session_clipboard_types | grep -Fxq "$1"
}

session_clipboard_is_empty() {
    [ -z "$(session_clipboard_types)" ]
}

scenario_terminal_paste_over_secret() {
    # Opt-in: needs Konsole. A password manager left a secret on the
    # clipboard, flagged with x-kde-passwordManagerHint. Paste must still
    # deliver the replacement, and the clipboard must end up empty rather
    # than holding the secret again.
    if ! command -v konsole >/dev/null 2>&1 || ! command -v wl-copy >/dev/null 2>&1; then
        printf 'konsole or wl-copy is not installed'
        return 2
    fi
    [ -x "$bin/wx-e2e-secret-clip" ] || {
        printf 'wx-e2e-secret-clip is not available'
        return 2
    }
    e2e_extra_settings='terminal_apps = ["org.kde.konsole"]
terminal_paste = "multiline"'
    write_config <<'EOF'
[[expansion]]
trigger = ";ml"
replacement = "first line\nsecond line"
EOF
    e2e_extra_settings=''
    out="$case_dir/terminal.bin"
    : >"$out"
    recorder="$case_dir/record.sh"
    printf '#!/bin/sh\nstty -icanon -echo min 1\nexec cat > "%s"\n' "$out" >"$recorder"
    chmod +x "$recorder"
    QT_QPA_PLATFORM=wayland konsole --nofork --separate -e "$recorder" \
        >>"$case_dir/konsole.log" 2>&1 &
    konsole_pid=$!
    sink_pids="$sink_pids $konsole_pid"
    sleep 4
    kill -0 "$konsole_pid" 2>/dev/null || {
        printf 'Konsole did not start: %s' "$(tail -n 1 "$case_dir/konsole.log" | cut -c 1-200)"
        return 2
    }
    "$bin/wx-e2e-secret-clip" "not-a-real-secret" >>"$case_dir/secret-clip.log" 2>&1 &
    secret_pid=$!
    sink_pids="$sink_pids $secret_pid"
    activate org.kde.konsole || :
    start_daemon || return 2
    if ! wait_until 50 terminal_paste_active; then
        printf 'WayExpand did not confirm Konsole paste mode before input'
        return 2
    fi
    expected="first line
second line"
    expected_bytes=$(printf '%s' "$expected" | wc -c)
    confirmed_transfer_count=0
    for iteration in 1 2 3; do
        if [ "$iteration" -gt 1 ]; then
            "$bin/wx-e2e-secret-clip" "not-a-real-secret" \
                >>"$case_dir/secret-clip.log" 2>&1 &
            secret_pid=$!
            sink_pids="$sink_pids $secret_pid"
        fi
        # Clipboard-manager activity can outlive the previous iteration and
        # disturb KWin's activation ordering. Reassert the destination for
        # every transaction rather than treating the first focus as stable
        # across clipboard-owner changes.
        activate org.kde.konsole || {
            printf 'attempt %s: could not refocus Konsole after seeding the clipboard' "$iteration"
            return 2
        }
        wait_until 30 session_clipboard_types_include x-kde-passwordManagerHint || {
            printf 'attempt %s: could not seed a password-manager clipboard selection' "$iteration"
            return 2
        }
        if ! wait_until 20 focused_app_is org.kde.konsole; then
            focused=$("$app_bin/wayexpand" debug --focused-app-id --json 2>/dev/null || true)
            printf 'attempt %s: Konsole was not the confirmed focused destination before input (%s)' \
                "$iteration" "$(printf '%s' "$focused" | cut -c 1-240)"
            return 1
        fi
        if ! wait_until 20 terminal_paste_active; then
            status=$(daemon_status 2>/dev/null || true)
            printf '%s\n' "$status" >"$case_dir/status-before-attempt-$iteration.txt"
            printf 'attempt %s: terminal paste mode did not become active after Konsole focus (mode=%s destination=%s failure=%s)' \
                "$iteration" \
                "$(status_field "$status" terminal_paste)" \
                "$(status_field "$status" terminal_paste_destination)" \
                "$(status_field "$status" terminal_paste_last_failure)"
            return 1
        fi
        status=$(daemon_status 2>/dev/null || true)
        printf '%s\n' "$status" >"$case_dir/status-before-attempt-$iteration.txt"
        if ! printf '%s\n' "$status" | grep -Fxq 'terminal_paste=multiline'; then
            printf 'attempt %s: terminal paste mode was not active before input (mode=%s)' \
                "$iteration" \
                "$(printf '%s\n' "$status" | sed -n 's/^terminal_paste=//p')"
            return 1
        fi
        output_before=$(wc -c <"$out")
        "$bin/wx-e2e-type" text ";ml" >>"$case_dir/type.log" 2>&1 || return 2
        sleep 0.3
        daemon_sees ";ml" || {
            printf 'attempt %s: could not deliver the trigger to the simulated capture source' \
                "$iteration"
            return 2
        }
        expected_len=$((output_before + expected_bytes + 6))
        if ! wait_until 50 file_has_at_least "$out" "$expected_len"; then
            status=$(daemon_status 2>/dev/null || true)
            printf '%s\n' "$status" >"$case_dir/status-after-input.txt"
            printf 'attempt %s: ' "$iteration"
            terminal_paste_output_timeout "$out" "$expected_len" "$status"
            return 1
        fi
        sleep 0.5
        got="$case_dir/got-$iteration.txt"
        tail -c +$((output_before + 7)) "$out" >"$got"
        printf '%s' "$expected" >"$case_dir/expected.txt"
        status=$(daemon_status 2>/dev/null || true)
        printf '%s\n' "$status" >"$case_dir/status-attempt-$iteration.txt"
        if ! cmp -s "$case_dir/expected.txt" "$got"; then
            failure=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_last_failure=//p')
            stage=$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_last_stage=//p')
            printf 'attempt %s: pasted bytes differ: expected=%s got=%s (terminal_paste_last_stage=%s terminal_paste_last_failure=%s)' \
                "$iteration" "$expected_bytes" "$(wc -c <"$got")" "${stage:-unknown}" "${failure:-unknown}"
            return 1
        fi
        if wait_until 5 terminal_paste_count_at_least "$iteration"; then
            transfer_confirmed=yes
            confirmed_transfer_count=$iteration
        else
            transfer_confirmed=no
        fi
        status=$(daemon_status 2>/dev/null || true)
        printf '%s\n' "$status" >"$case_dir/status-attempt-$iteration.txt"
        if wait_until 30 session_clipboard_is_empty; then
            clipboard_empty=yes
        else
            clipboard_empty=no
        fi
        if kill -0 "$secret_pid" 2>/dev/null; then
            secret_replaced=no
        else
            secret_replaced=yes
        fi
        if [ "$clipboard_empty" != yes ] || [ "$secret_replaced" != yes ]; then
            status=$(daemon_status 2>/dev/null || true)
            printf '%s\n' "$status" >"$case_dir/status-attempt-$iteration.txt"
            printf 'attempt %s: exact_text=yes transfer_confirmed=%s clipboard_empty=%s secret_owner_replaced=%s (pasted=%s fallback=%s failure=%s clipboard_types=%s)' \
                "$iteration" "$transfer_confirmed" "$clipboard_empty" "$secret_replaced" \
                "$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_total=//p')" \
                "$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_fallbacks_total=//p')" \
                "$(printf '%s\n' "$status" | sed -n 's/^terminal_paste_last_failure=//p')" \
                "$(session_clipboard_types | tr '\n' ' ')"
            return 1
        fi
    done
    status=$(daemon_status 2>/dev/null || true)
    dispatch_window_transfers=$(status_field "$status" terminal_paste_dispatch_window_transfers_total)
    printf '3/3 exact target insertions delivered %s bytes; each secret selection was replaced and clipboard left empty; daemon confirmed %s/3 post-barrier clipboard transfers and observed %s complete dispatch-window transfers (reader not identifiable; last stage=%s failure=%s)' \
        "$expected_bytes" "$confirmed_transfer_count" "${dispatch_window_transfers:-unknown}" \
        "$(status_field "$status" terminal_paste_last_stage)" \
        "$(status_field "$status" terminal_paste_last_failure)"
}

scenario_terminal_paste_shortcut() {
    # Isolate the production libei modifier chord from WayExpand's clipboard
    # lifetime. If this control fails, the target will receive Ctrl+V (0x16)
    # instead of pasting, independent of expansion matching or ownership.
    if ! command -v konsole >/dev/null 2>&1 || ! command -v wl-copy >/dev/null 2>&1; then
        printf 'konsole or wl-copy is not installed'
        return 2
    fi
    out="$case_dir/terminal.bin"
    ready="$case_dir/recorder.ready"
    : >"$out"
    rm -f "$ready"
    recorder="$case_dir/record.sh"
    printf '#!/bin/sh\nstty -icanon -echo min 1\n: > "%s"\nexec cat > "%s"\n' "$ready" "$out" >"$recorder"
    chmod +x "$recorder"
    QT_QPA_PLATFORM=wayland konsole --nofork --separate -e "$recorder" \
        >>"$case_dir/konsole.log" 2>&1 &
    konsole_pid=$!
    sink_pids="$sink_pids $konsole_pid"
    # Each precondition is confirmed rather than assumed after a fixed
    # sleep, so a failure says which one did not hold.
    wait_until 300 test -e "$ready" || {
        printf 'Konsole did not start its recorder: %s' "$(tail -n 1 "$case_dir/konsole.log" | cut -c 1-200)"
        return 2
    }
    # Over ext-data-control: wl-copy and wl-paste map a window on KWin and
    # take keyboard focus from Konsole.
    seed_session_clipboard 'shortcut-paste-ok' || {
        printf 'the seeded clipboard text never became available: types=%s' \
            "$(session_clipboard_types | tr '\n' ' ')"
        return 2
    }
    # A plain key proves Konsole's terminal has keyboard focus (wl-copy may
    # have taken it briefly) before the shortcut is sent.
    "$bin/wx-e2e-type" keys k >>"$case_dir/type.log" 2>&1 || return 2
    wait_until 100 file_has_at_least "$out" 1 || {
        printf 'Konsole never received a plain key: it does not have keyboard focus'
        return 2
    }
    "$bin/wx-e2e-type" chord v ctrl shift >>"$case_dir/type.log" 2>&1 || return 2
    expected=kshortcut-paste-ok
    expected_bytes=$(printf '%s' "$expected" | wc -c)
    wait_until 30 file_has_at_least "$out" "$expected_bytes" || {
        # Terminals send ^V (0x16) for Ctrl+V and for an uncaught
        # Ctrl+Shift+V alike, so 0x16 alone cannot say whether Shift was
        # lost or Konsole failed to read the clipboard. Shift+K through the
        # same chord path tells them apart: "K" means Shift arrives.
        received=$(od -An -tx1 "$out" | tr -s ' ' | cut -c 1-60)
        received_count=$(wc -c <"$out")
        shift_check=unknown
        if "$bin/wx-e2e-type" chord k shift >>"$case_dir/type.log" 2>&1 &&
            wait_until 30 file_has_at_least "$out" $((received_count + 1)); then
            case $(tail -c 1 "$out" | od -An -tx1 | tr -d ' ') in
                4b) shift_check='Shift+K gave K, so Shift arrives and the paste itself failed' ;;
                6b) shift_check='Shift+K gave k, so Shift was lost' ;;
                *) shift_check="Shift+K gave byte $(tail -c 1 "$out" | od -An -tx1 | tr -d ' ')" ;;
            esac
        else
            shift_check='Shift+K produced nothing'
        fi
        printf 'Ctrl+Shift+V did not paste the seeded text (received=%s bytes: %s; %s; clipboard types: %s)' \
            "$received_count" "$received" "$shift_check" \
            "$(session_clipboard_types | tr '\n' ' ')"
        return 1
    }
    printf '%s' "$expected" >"$case_dir/expected.txt"
    if ! cmp -s "$case_dir/expected.txt" "$out"; then
        printf 'Ctrl+Shift+V inserted unexpected bytes (received=%s)' "$(wc -c <"$out")"
        return 1
    fi
    printf 'Ctrl+Shift+V inserted the exact clipboard payload into Konsole'
}

# --- clipboard features on the paste route (KWin: libei + ext-data-control)

# clip_offer [--primary] offer TYPE=FILE...: own the selection in the
# background with wx-e2e-clip; sets clip_offer_pid.
clip_offer() {
    "$bin/wx-e2e-clip" "$@" >>"$case_dir/clip.log" 2>&1 &
    clip_offer_pid=$!
    sink_pids="$sink_pids $clip_offer_pid"
}

# seed_session_clipboard TEXT: own the session clipboard with TEXT as
# text/plain;charset=utf-8 and wait until it reads back. wl-copy maps a
# toplevel on KWin to take the selection, moving keyboard focus away from
# the window a scenario is about to type into, and the focus can come back
# only after the read-back succeeds; wx-e2e-clip owns it over
# ext-data-control without a surface. wl-copy is used only where that
# helper is not built or the compositor lacks ext-data-control.
seed_session_clipboard() {
    if [ -x "$bin/wx-e2e-clip" ]; then
        printf '%s' "$1" >"$case_dir/clipboard-seed"
        clip_offer offer "text/plain;charset=utf-8=$case_dir/clipboard-seed"
        if wait_until 30 session_clipboard_is "$1"; then
            return 0
        fi
        # Why did the seed not read back? Only a helper that exited because
        # the protocol is missing allows wl-copy.
        if kill -0 "$clip_offer_pid" 2>/dev/null; then
            kill "$clip_offer_pid" 2>/dev/null || true
            printf 'wx-e2e-clip offered the seed, but it never read back\n' \
                >>"$case_dir/clipboard.log"
            return 1
        fi
        clip_status=0
        wait "$clip_offer_pid" 2>/dev/null || clip_status=$?
        if [ "$clip_status" -ne 3 ] || ! clipboard_fallback_allowed; then
            printf 'wx-e2e-clip exited with status %s before the seed read back\n' \
                "$clip_status" >>"$case_dir/clipboard.log"
            return 1
        fi
    fi
    printf '%s' "$1" | wl-copy --type='text/plain;charset=utf-8' \
        2>>"$case_dir/clipboard.log" || return 1
    wait_until 30 session_clipboard_is "$1"
}

# clear_session_clipboard: empty the session clipboard, with the
# focus-preserving helper where it can, like seed_session_clipboard.
clear_session_clipboard() {
    if [ -x "$bin/wx-e2e-clip" ]; then
        clip_status=0
        "$bin/wx-e2e-clip" clear 2>>"$case_dir/clipboard.log" || clip_status=$?
        [ "$clip_status" -eq 3 ] && clipboard_fallback_allowed || return "$clip_status"
    fi
    wl-copy --clear 2>>"$case_dir/clipboard.log"
}

# clip_types_include [--primary] TYPE
clip_types_include() {
    if [ "$1" = --primary ]; then
        "$bin/wx-e2e-clip" --primary types 2>/dev/null | grep -Fxq "$2"
    else
        "$bin/wx-e2e-clip" types 2>/dev/null | grep -Fxq "$1"
    fi
}

# clip_text_is [--primary] TEXT
clip_text_is() {
    if [ "$1" = --primary ]; then
        [ "$("$bin/wx-e2e-clip" --primary read 'text/plain;charset=utf-8' 2>/dev/null)" = "$2" ]
    else
        [ "$("$bin/wx-e2e-clip" read 'text/plain;charset=utf-8' 2>/dev/null)" = "$1" ]
    fi
}

# start_konsole_recorder: a Konsole whose terminal writes every byte it
# receives to $out, raw. Sets out and konsole_pid.
start_konsole_recorder() {
    out="$case_dir/terminal.bin"
    : >"$out"
    recorder="$case_dir/record.sh"
    printf '#!/bin/sh\nstty -icanon -echo min 1\nexec cat > "%s"\n' "$out" >"$recorder"
    chmod +x "$recorder"
    QT_QPA_PLATFORM=wayland konsole --nofork --separate -e "$recorder" \
        >>"$case_dir/konsole.log" 2>&1 &
    konsole_pid=$!
    sink_pids="$sink_pids $konsole_pid"
    sleep 4
    kill -0 "$konsole_pid" 2>/dev/null || {
        printf 'Konsole did not start: %s' "$(tail -n 1 "$case_dir/konsole.log" | cut -c 1-200)"
        return 1
    }
}

# konsole_expands TRIGGER EXPECTED: type TRIGGER into the focused Konsole
# and check that, after the trigger and its erasure, EXPECTED arrived byte
# for byte.
konsole_expands() {
    output_before=$(wc -c <"$out")
    "$bin/wx-e2e-type" text "$1" >>"$case_dir/type.log" 2>&1 || return 2
    sleep 0.3
    daemon_sees "$1" || return 2
    # The trigger's bytes, one DEL per trigger character, then the paste.
    trigger_bytes=$(printf '%s' "$1" | wc -c)
    expected_bytes=$(printf '%s' "$2" | wc -c)
    expected_len=$((output_before + 2 * trigger_bytes + expected_bytes))
    if ! wait_until 50 file_has_at_least "$out" "$expected_len"; then
        status=$(daemon_status 2>/dev/null || true)
        printf '%s\n' "$status" >"$case_dir/status-after-input.txt"
        terminal_paste_output_timeout "$out" "$expected_len" "$status"
        return 1
    fi
    sleep 0.5
    tail -c +$((output_before + 2 * trigger_bytes + 1)) "$out" >"$case_dir/got.txt"
    printf '%s' "$2" >"$case_dir/expected.txt"
    cmp -s "$case_dir/expected.txt" "$case_dir/got.txt" || {
        status=$(daemon_status 2>/dev/null || true)
        printf 'pasted bytes differ: expected=%s got=%s (stage=%s failure=%s)' \
            "$expected_bytes" "$(wc -c <"$case_dir/got.txt")" \
            "$(status_field "$status" terminal_paste_last_stage)" \
            "$(status_field "$status" terminal_paste_last_failure)"
        return 1
    }
}

scenario_terminal_paste_primary_selection() {
    # With terminal_paste_selection = "primary", a listed terminal gets the
    # replacement through the primary selection and Shift+Insert. The
    # clipboard is never touched (its owner keeps it), and the previous
    # primary selection is restored afterwards.
    command -v konsole >/dev/null 2>&1 || {
        printf 'konsole is not installed'
        return 2
    }
    e2e_extra_settings='terminal_apps = ["org.kde.konsole"]
terminal_paste = "multiline"
terminal_paste_selection = "primary"'
    printf '%s\n' '[[expansion]]' 'trigger = ";ml"' \
        'replacement = "first line\nsecond line"' | write_config
    e2e_extra_settings=''
    # Konsole's Shift+Insert pastes the clipboard; its "Paste Selection"
    # action (paste-selection, Ctrl+Shift+Insert by default) pastes the
    # primary selection. Bind Shift+Insert to it the way a user of this mode
    # would. A user ui file older than the shipped one contributes only its
    # shortcuts, which KXMLGUI merges into the shipped interface. The
    # session HOME is private; an existing file is never overwritten.
    konsole_ui="${XDG_DATA_HOME:-$HOME/.local/share}/kxmlgui5/konsole/sessionui.rc"
    [ ! -e "$konsole_ui" ] || {
        printf 'refusing to replace an existing %s' "$konsole_ui"
        return 2
    }
    mkdir -p "${konsole_ui%/*}"
    printf '%s\n' '<!DOCTYPE gui SYSTEM "kpartgui.dtd">' \
        '<gui name="session" version="1">' \
        ' <ActionProperties scheme="Default">' \
        '  <Action name="edit_paste" shortcut="Ctrl+Shift+V"/>' \
        '  <Action name="paste-selection" shortcut="Shift+Ins"/>' \
        ' </ActionProperties>' \
        '</gui>' >"$konsole_ui"
    start_konsole_recorder
    konsole_started=$?
    rm -f "$konsole_ui"
    [ "$konsole_started" -eq 0 ] || return 2
    printf 'keep-me' >"$case_dir/clipboard.txt"
    printf 'old-primary' >"$case_dir/primary.txt"
    clip_offer offer "text/plain;charset=utf-8=$case_dir/clipboard.txt"
    clipboard_owner=$clip_offer_pid
    wait_until 30 clip_text_is keep-me || {
        printf 'could not seed the session clipboard'
        return 2
    }
    clip_offer --primary offer "text/plain;charset=utf-8=$case_dir/primary.txt"
    wait_until 30 clip_text_is --primary old-primary || {
        printf 'the compositor offers no primary selection over ext-data-control'
        return 2
    }
    activate org.kde.konsole || :
    # Before WayExpand runs: Shift+Insert must paste the primary selection
    # in this Konsole, or the scenario would test Konsole, not WayExpand.
    probe_before=$(wc -c <"$out")
    "$bin/wx-e2e-type" chord Insert shift >>"$case_dir/type.log" 2>&1 || return 2
    if ! wait_until 30 file_has_at_least "$out" $((probe_before + 11)) ||
        [ "$(tail -c 11 "$out")" != old-primary ]; then
        printf 'Konsole did not paste the primary selection with Shift+Insert (got %s bytes)' \
            "$(($(wc -c <"$out") - probe_before))"
        return 2
    fi
    start_daemon || return 2
    wait_until 50 terminal_paste_active || {
        printf 'WayExpand did not confirm Konsole paste mode before input'
        return 2
    }
    status=$(daemon_status 2>/dev/null || true)
    paste_key=$(status_field "$status" terminal_paste_shortcut)
    [ "$paste_key" = shift_insert ] || {
        printf 'status reports terminal_paste_shortcut=%s, not shift_insert' "${paste_key:-missing}"
        return 1
    }
    konsole_expands ";ml" "first line
second line" || return $?
    if ! kill -0 "$clipboard_owner" 2>/dev/null || ! clip_text_is keep-me; then
        printf 'the clipboard was taken or changed; it should not be touched'
        return 1
    fi
    wait_until 30 clip_text_is --primary old-primary || {
        printf 'the previous primary selection was not restored (now: %s)' \
            "$("$bin/wx-e2e-clip" --primary read 'text/plain;charset=utf-8' 2>/dev/null |
                cut -c 1-40)"
        return 1
    }
    printf 'pasted with Shift+Insert from the primary selection; clipboard untouched; primary restored'
}

scenario_terminal_paste_keeps_image_clipboard() {
    # The clipboard holds an image with a text version. A terminal paste
    # borrows the clipboard and must give back both, the image byte for
    # byte.
    command -v konsole >/dev/null 2>&1 || {
        printf 'konsole is not installed'
        return 2
    }
    e2e_extra_settings='terminal_apps = ["org.kde.konsole"]
terminal_paste = "multiline"'
    printf '%s\n' '[[expansion]]' 'trigger = ";ml"' \
        'replacement = "first line\nsecond line"' | write_config
    e2e_extra_settings=''
    start_konsole_recorder || return 2
    # A 1x1 PNG.
    printf '%s' 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==' |
        base64 -d >"$case_dir/image.png"
    printf 'image caption' >"$case_dir/caption.txt"
    clip_offer offer "image/png=$case_dir/image.png" \
        "text/plain;charset=utf-8=$case_dir/caption.txt"
    wait_until 30 clip_types_include image/png || {
        printf 'could not seed an image on the session clipboard'
        return 2
    }
    activate org.kde.konsole || :
    start_daemon || return 2
    wait_until 50 terminal_paste_active || {
        printf 'WayExpand did not confirm Konsole paste mode before input'
        return 2
    }
    konsole_expands ";ml" "first line
second line" || return $?
    wait_until 30 clip_types_include image/png || {
        printf 'the image was not restored; clipboard types: %s' \
            "$("$bin/wx-e2e-clip" types 2>/dev/null | tr '\n' ' ')"
        return 1
    }
    "$bin/wx-e2e-clip" read image/png >"$case_dir/restored.png" 2>>"$case_dir/clip.log"
    cmp -s "$case_dir/image.png" "$case_dir/restored.png" || {
        printf 'the restored image differs: %s bytes, expected %s' \
            "$(wc -c <"$case_dir/restored.png")" "$(wc -c <"$case_dir/image.png")"
        return 1
    }
    clip_text_is 'image caption' || {
        printf 'the restored text version differs'
        return 1
    }
    printf 'pasted exactly; image/png restored byte for byte with its text version'
}

scenario_rich_snippet_pastes_html() {
    # A snippet with an html version reaches a browser's editable area as
    # formatted text through the clipboard and Ctrl+V, and the previous
    # clipboard comes back.
    browser_bin=${E2E_BROWSER_PATH:-}
    if [ -z "$browser_bin" ]; then
        browser_bin=$(command -v google-chrome-stable || command -v google-chrome ||
            command -v chromium || true)
    fi
    if [ -z "$browser_bin" ] || ! command -v python3 >/dev/null 2>&1; then
        printf 'Google Chrome or Chromium, or Python 3, is not installed'
        return 2
    fi
    e2e_extra_settings='raw_capture_fallback_enabled = true
raw_capture_apps = ["app_id_glob:*"]'
    printf '%s\n' '[[expansion]]' 'trigger = ";;r"' 'replacement = "Best regards"' \
        'html = "<b>Best</b> regards"' | write_config
    e2e_extra_settings=''
    start_sink e2e-a || return 2
    start_daemon || return 2
    activate e2e-a || return 2
    wait_until 30 focused_app_is e2e-a || {
        printf 'KWin tracker did not confirm the neutral starting window'
        return 2
    }
    cat >"$case_dir/browser.html" <<'HTML'
<!doctype html>
<meta charset="utf-8">
<div id="rich" contenteditable="true" style="min-height:4em"></div>
<script>
const rich = document.querySelector("#rich");
function bold() {
  return [...rich.querySelectorAll("*")].some(
    (element) => Number(getComputedStyle(element).fontWeight) >= 600);
}
function report() {
  const text = rich.textContent.replace(/\u00a0/g, " ");
  if (text === "Best regards" && bold()) document.title = "WX-RICH-OK";
  else if (text === "Best regards") document.title = "WX-RICH-PLAIN";
  else if (text.includes(";;r")) document.title = "WX-RICH-TRIGGER";
  else document.title = "WX-OTHER";
}
rich.addEventListener("input", report);
document.title = "WX-READY";
rich.focus();
</script>
HTML
    browser_url_file="$work/rich.html"
    cp "$case_dir/browser.html" "$browser_url_file"
    browser_profile="$case_dir/chromium-profile"
    "$browser_bin" --no-sandbox --ozone-platform=wayland \
        --user-data-dir="$browser_profile" --no-first-run --no-default-browser-check \
        --disable-features=DialMediaRouteProvider --remote-debugging-port=0 \
        --remote-allow-origins='*' --app="file://$browser_url_file" \
        >>"$case_dir/chromium.log" 2>&1 &
    sink_pids="$sink_pids $!"
    wait_until 100 browser_title_is WX-READY || {
        printf 'Chromium did not expose the controlled editable area'
        return 2
    }
    activate_browser_window || {
        printf 'could not focus the controlled browser window'
        return 2
    }
    wait_until 30 browser_is_focused || {
        printf 'controlled browser was not the tracked focus'
        return 2
    }
    printf 'clipboard-sentinel' >"$case_dir/sentinel.txt"
    clip_offer offer "text/plain;charset=utf-8=$case_dir/sentinel.txt"
    wait_until 30 clip_text_is clipboard-sentinel || {
        printf 'could not seed the session clipboard'
        return 2
    }
    wait_until 50 focused_app_known || {
        printf 'WayExpand could not confirm browser focus'
        return 2
    }
    "$bin/wx-e2e-type" text ";;r" >>"$case_dir/type.log" 2>&1 || return 2
    daemon_sees ";;r"
    wait_until 50 browser_title_is WX-RICH-OK || {
        status=$(daemon_status 2>/dev/null || true)
        printf '%s\n' "$status" >"$case_dir/status-after-rich.txt"
        if browser_title_is WX-RICH-PLAIN; then
            printf 'the snippet arrived as plain text, without its formatting'
        elif browser_title_is WX-RICH-TRIGGER; then
            printf 'the trigger remained in the editable area'
        else
            printf 'the editable area did not receive the snippet (stage=%s failure=%s)' \
                "$(status_field "$status" terminal_paste_last_stage)" \
                "$(status_field "$status" terminal_paste_last_failure)"
        fi
        return 1
    }
    wait_until 30 clip_text_is clipboard-sentinel || {
        printf 'the previous clipboard was not restored after the formatted paste'
        return 1
    }
    printf 'formatted snippet pasted as bold HTML into Chromium; clipboard restored'
}

scenario_browser_expansion_does_not_paste_stale_clipboard() {
    browser_short_trigger=';;h'
    browser_multiline_trigger=';;ml'
    saved_keystroke_max_chars=${e2e_keystroke_max_chars:-}
    e2e_keystroke_max_chars=8
    browser_bin=${E2E_BROWSER_PATH:-}
    if [ -n "$browser_bin" ] && [ ! -x "$browser_bin" ]; then
        printf 'Configured browser is not executable: %s' "$browser_bin"
        return 2
    fi
    if [ -z "$browser_bin" ]; then
        browser_bin=$(command -v google-chrome-stable || command -v google-chrome ||
            command -v chromium || true)
    fi
    if [ -z "$browser_bin" ] || ! command -v wl-copy >/dev/null 2>&1 ||
        ! command -v python3 >/dev/null 2>&1; then
        printf 'Google Chrome or Chromium, wl-copy, or Python 3 is not installed'
        return 2
    fi
    e2e_extra_settings='raw_capture_fallback_enabled = true
raw_capture_apps = ["app_id_glob:*"]
terminal_paste = "multiline"'
    write_config <<'EOF'
[[expansion]]
trigger = ";;h"
replacement = "Hello from Wayland!"

[[expansion]]
trigger = ";;ml"
replacement = "first line\nsecond line"
EOF
    # Start with a neutral, tracked text field so the browser must produce a
    # distinct focus transition after the tracker subscription is live.
    start_sink e2e-a || return 2
    start_daemon || return 2
    activate e2e-a || return 2
    wait_until 30 focused_app_is e2e-a || {
        printf 'KWin tracker did not confirm the neutral starting window; '
        "$app_bin/wayexpand" debug --focused-app-id --json 2>/dev/null |
            tee "$case_dir/focus-debug.log" | tr '\n' ' '
        return 2
    }
    cp "$WAYEXPAND_CONFIG" "$case_dir/config-under-test.toml"
    e2e_extra_settings=''
    e2e_keystroke_max_chars=$saved_keystroke_max_chars

    cat >"$case_dir/browser.html" <<'EOF'
<!doctype html>
<meta charset="utf-8">
<textarea id="short" autofocus></textarea>
<textarea id="multiline"></textarea>
<script>
const shortField = document.querySelector("#short");
const multilineField = document.querySelector("#multiline");
function report() {
  if (multilineField.value === "first line\nsecond line") document.title = "WX-MULTILINE-OK";
  else if (multilineField.value === "clipboard-sentinel") document.title = "WX-MULTILINE-STALE-CLIPBOARD";
  else if (multilineField.value === ";;ml") document.title = "WX-MULTILINE-TRIGGER";
  else if (shortField.value === "Hello from Wayland!") document.title = "WX-SHORT-OK";
  else if (shortField.value === "clipboard-sentinel") document.title = "WX-SHORT-STALE-CLIPBOARD";
  else if (shortField.value === ";;h") document.title = "WX-SHORT-TRIGGER";
  else document.title = "WX-OTHER";
}
shortField.addEventListener("input", report);
multilineField.addEventListener("input", report);
// Diagnostics: a bounded history of input and focus events, published with
// the focus state in the URL fragment, which DevTools' /json/list reports.
// Only the synthetic test text appears in it.
const events = [];
function publish() {
  const active = document.activeElement;
  const state = {
    focused: active ? active.id || active.tagName : null,
    documentFocused: document.hasFocus(),
    short: shortField.value,
    multiline: multilineField.value,
    events,
  };
  history.replaceState(null, "", "#" + encodeURIComponent(JSON.stringify(state)));
}
function record(event) {
  const target = event.target;
  events.push([
    Math.round(performance.now()),
    event.type,
    target && target.id ? target.id : null,
    event.inputType || event.key || null,
    target && "value" in target ? target.value : null,
  ]);
  if (events.length > 40) events.shift();
  publish();
}
for (const name of ["focus", "blur", "keydown", "keyup", "beforeinput", "input", "paste"]) {
  document.addEventListener(name, record, true);
}
window.addEventListener("focus", publish);
window.addEventListener("blur", publish);
setInterval(publish, 100);
document.title = "WX-READY";
shortField.focus();
publish();
</script>
EOF
    # Chromium derives its native resource class from the file URL. Keep the
    # actual test page path short enough for the local focused-app diagnostic's
    # bounded identifier length, without overriding Chromium's application
    # identity with --class.
    browser_url_file="$work/browser.html"
    cp "$case_dir/browser.html" "$browser_url_file"
    browser_profile="$case_dir/chromium-profile"
    profile="$browser_profile"
    # Keep Chromium's native app identity. Overriding --class hides the
    # browser process from KWin's focused-window tracker and makes this test
    # unable to prove it has a safe paste destination.
    "$browser_bin" --no-sandbox --ozone-platform=wayland \
        --user-data-dir="$profile" --no-first-run --no-default-browser-check \
        --disable-features=DialMediaRouteProvider --remote-debugging-port=0 \
        --remote-allow-origins='*' --app="file://$browser_url_file" \
        >>"$case_dir/chromium.log" 2>&1 &
    chromium_pid=$!
    sink_pids="$sink_pids $chromium_pid"
    wait_until 100 browser_title_is WX-READY || {
        printf 'Chromium did not expose the controlled browser field'
        return 2
    }
    activate_browser_window || {
        printf 'could not focus the controlled browser window'
        return 2
    }
    wait_until 30 browser_is_focused || {
        printf 'controlled browser was not the tracked focus; '
        "$app_bin/wayexpand" debug --focused-app-id --json 2>/dev/null |
            tee "$case_dir/focus-debug.log" | tr '\n' ' '
        return 2
    }
    seed_session_clipboard 'clipboard-sentinel' || {
        printf 'could not seed the private session clipboard'
        return 2
    }
    wait_until 50 focused_app_known || {
        printf 'WayExpand could not confirm browser focus'
        return 2
    }
    wait_until 50 browser_short_field_ready || {
        printf 'the browser field was not focused and empty before typing (%s)' \
            "$(browser_page_diagnosis)"
        return 2
    }

    "$bin/wx-e2e-type" text "$browser_short_trigger" >>"$case_dir/type.log" 2>&1 || return 2
    daemon_sees "$browser_short_trigger"
    wait_until 50 browser_title_is WX-SHORT-OK || {
        if browser_title_is WX-SHORT-STALE-CLIPBOARD; then
            printf 'short browser expansion pasted the old clipboard selection'
        else
            printf 'short browser expansion did not reach the expected field'
        fi
        printf ' (%s)' "$(browser_page_diagnosis)"
        daemon_status >"$case_dir/status-after-short-browser-trigger.txt" 2>&1 || true
        return 1
    }
    wait_until 30 session_clipboard_is 'clipboard-sentinel' || {
        status=$(daemon_status 2>/dev/null || true)
        printf '%s\n' "$status" >"$case_dir/status-after-short-browser-paste.txt"
        printf 'short browser expansion did not restore the original clipboard within 3 seconds (stage=%s failure=%s clipboard_types=%s)' \
            "$(status_field "$status" terminal_paste_last_stage)" \
            "$(status_field "$status" terminal_paste_last_failure)" \
            "$(session_clipboard_types | tr '\n' ' ')"
        return 1
    }

    "$bin/wx-e2e-type" key Tab >>"$case_dir/type.log" 2>&1 || return 2
    "$bin/wx-e2e-type" text "$browser_multiline_trigger" >>"$case_dir/type.log" 2>&1 || return 2
    daemon_sees "$browser_multiline_trigger"
    wait_until 50 browser_title_is WX-MULTILINE-OK || {
        if browser_title_is WX-MULTILINE-STALE-CLIPBOARD; then
            printf 'multiline browser expansion pasted the old clipboard selection'
        elif browser_title_is WX-MULTILINE-TRIGGER; then
            printf 'multiline browser trigger remained in the field'
        elif browser_title_is WX-SHORT-OK; then
            printf 'multiline browser field received no input'
        elif browser_title_is WX-OTHER; then
            printf 'multiline browser field changed to unexpected content'
        else
            printf 'multiline browser expansion did not reach the expected field'
        fi
        daemon_status >"$case_dir/status-after-multiline-browser-trigger.txt" 2>&1 || true
        return 1
    }
    wait_until 30 session_clipboard_is 'clipboard-sentinel' || {
        printf 'clipboard was not restored after browser paste'
        return 1
    }
    status=$(daemon_status 2>/dev/null || true)
    pasted=$(status_field "$status" terminal_paste_total)
    dispatch_window_transfers=$(status_field "$status" terminal_paste_dispatch_window_transfers_total)
    printf 'short and multiline browser replacements appeared exactly; stale clipboard text was not inserted; clipboard restored after each; daemon observed %s post-barrier and %s dispatch-window clipboard reads' \
        "${pasted:-unknown}" "${dispatch_window_transfers:-unknown}"
}

scenario_output_latency() {
    status=''
    profiles=''
    latency_profiles=''
    small_profile=''
    small_replacement=x
    write_config <<EOF
[[expansion]]
trigger = ";s"
replacement = "$small_replacement"
EOF
    start_input_method_case start_sink || return 2
    latency_expected=''
    sample=0
    while [ "$sample" -lt 20 ]; do
        user_types e2e-a "${latency_expected};s" ";s" || return 1
        daemon_sees ";s"
        latency_expected="${latency_expected}${small_replacement}"
        wait_until 150 sink_text_is e2e-a "$latency_expected" || return 1
        sample=$((sample + 1))
    done
    attempts=0
    latency_profiles='[]'
    while [ "$attempts" -lt 50 ]; do
        status=$(daemon_status) || return 2
        profiles=$(printf '%s\n' "$status" | sed -n 's/^injection_latency_profiles=//p')
        latency_profiles=$(printf '%s' "$profiles" | jq -ce '
        [to_entries[] as $mode
         | "small" as $size
         | select($mode.value[$size].sample_count >= 20)
         | {
             backend_mode: $mode.key,
             size: $size,
             sample_count: $mode.value[$size].sample_count,
             window_count: $mode.value[$size].window_count,
             p50_us: $mode.value[$size].p50_us,
             p95_us: $mode.value[$size].p95_us,
             p99_us: $mode.value[$size].p99_us
           }]
        | sort_by(.size)
        ' 2>/dev/null) || latency_profiles='[]'
        if [ "$(printf '%s' "$latency_profiles" | jq 'length')" -ge 1 ]; then
            break
        fi
        sleep 0.1
        attempts=$((attempts + 1))
    done
    if [ "$(printf '%s' "$latency_profiles" | jq 'length')" -lt 1 ]; then
        printf 'small-output latency profile incomplete after %s polls: %s' "$attempts" "${profiles:-unavailable}"
        return 2
    fi
    small_profile=$(printf '%s' "$latency_profiles" | jq -ce '.[0]') || return 2
    printf 'small-output-latency-profile=%s ' "$small_profile"
    printf 'text_chars=%s cursor=%s' \
        "$(sink_field e2e-a text | wc -m | tr -d ' ')" \
        "$(sink_field e2e-a cursor)"
}

scenario_paced_output_raised_limit_applies() {
    # An explicitly raised limit allows paced replacement after the normal
    # compatibility and focus checks. This headless sink verifies final text;
    # it does not certify physical-keyboard overlap behavior.
    saved_keystroke_max_chars=${e2e_keystroke_max_chars:-}
    e2e_keystroke_max_chars=250
    replacement=$(head -c 128 /dev/zero | tr '\000' A)
    write_config <<EOF
[[expansion]]
trigger = ";long"
replacement = "$replacement"
EOF
    e2e_keystroke_max_chars=$saved_keystroke_max_chars
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";long" || return 2
    wait_until 100 sink_text_is e2e-a "$replacement" || {
        printf 'configured paced replacement did not reach the sink; '
        describe e2e-a
        return 1
    }
    status=$(daemon_status) || return 2
    uncertain_total=$(printf '%s\n' "$status" | sed -n 's/^output_uncertain_total=//p')
    partial_total=$(printf '%s\n' "$status" | sed -n 's/^output_partial_total=//p')
    if [ "${uncertain_total:-0}" -ne 0 ] || [ "${partial_total:-0}" -ne 0 ]; then
        printf 'completed sink insertion reported an uncertain or partial outcome'
        return 1
    fi
    describe e2e-a
}

scenario_paced_output_over_limit_refuses_before_erasing() {
    replacement=$(head -c 128 /dev/zero | tr '\000' A)
    # Use the production default limit of 8 characters.
    saved_keystroke_max_chars=${e2e_keystroke_max_chars:-}
    e2e_keystroke_max_chars=8
    write_config <<EOF
[[expansion]]
trigger = ";long"
replacement = "$replacement"
EOF
    e2e_keystroke_max_chars=$saved_keystroke_max_chars
    start_input_method_case start_sink || return 2
    status=$(daemon_status) || return 2
    case "$status" in
        *"inject_insertion_mode=libei keysym fallback"*) ;;
        *)
            printf 'route does not negotiate libei keysym fallback'
            return 2
            ;;
    esac

    expand_in e2e-a "" ";long" || return 2
    wait_until 30 expansion_rejection_reported || {
        printf 'replacement over the configured non-atomic limit was not rejected'
        return 1
    }
    status=$(daemon_status) || return 2
    printf '%s\n' "$status" >"$case_dir/status-after-refusal.txt"
    uncertain_total=$(printf '%s\n' "$status" | sed -n 's/^output_uncertain_total=//p')
    partial_total=$(printf '%s\n' "$status" | sed -n 's/^output_partial_total=//p')
    rejected=$(printf '%s\n' "$status" | sed -n 's/^expansions_rejected_total=//p')
    if [ "${rejected:-0}" -lt 1 ] ||
        [ "${uncertain_total:-0}" -ne 0 ] || [ "${partial_total:-0}" -ne 0 ]; then
        printf 'preflight refusal unexpectedly recorded output as attempted or partial'
        return 1
    fi
    if ! sink_text_is e2e-a ";long"; then
        printf 'preflight refusal changed the target before output; '
        describe e2e-a
        return 1
    fi
    describe e2e-a
}

scenario_paced_refusal_preserves_follow_up_input() {
    # The default keystroke_max_chars (8) must refuse this long paced
    # replacement before deleting the trigger. Physical-keyboard overlap
    # remains a separate certification requirement; this headless test proves
    # only the preflight refusal and preservation of subsequent client input.
    replacement=$(head -c 128 /dev/zero | tr '\000' A)
    # Use the production default limit of 8 characters.
    saved_keystroke_max_chars=${e2e_keystroke_max_chars:-}
    e2e_keystroke_max_chars=8
    write_config <<EOF
[[expansion]]
trigger = ";long"
replacement = "$replacement"
[[expansion]]
trigger = ";next"
replacement = "SECOND-EXPANSION-MUST-NOT-RUN"
EOF
    e2e_keystroke_max_chars=$saved_keystroke_max_chars
    start_input_method_case start_sink || return 2
    status=$(daemon_status) || return 2
    case "$status" in
        *"inject_insertion_mode=libei keysym fallback"*) ;;
        *)
            printf 'route does not negotiate non-atomic libei keysym fallback'
            return 2
            ;;
    esac

    expand_in e2e-a "" ";long" || return 2
    wait_until 30 expansion_rejection_reported || {
        printf 'long paced output was not refused before erasing; '
        describe e2e-a
        return 1
    }
    status=$(daemon_status) || return 2
    printf '%s\n' "$status" >"$case_dir/status-after-limit-refusal.txt"
    uncertain_total=$(printf '%s\n' "$status" | sed -n 's/^output_uncertain_total=//p')
    partial_total=$(printf '%s\n' "$status" | sed -n 's/^output_partial_total=//p')
    rejected=$(printf '%s\n' "$status" | sed -n 's/^expansions_rejected_total=//p')
    if [ "${rejected:-0}" -lt 1 ] ||
        [ "${uncertain_total:-0}" -ne 0 ] || [ "${partial_total:-0}" -ne 0 ]; then
        printf 'preflight refusal did not preserve a certain, unmodified outcome; '
        printf 'rejected=%s uncertain=%s partial=%s ' "${rejected:-unavailable}" \
            "${uncertain_total:-unavailable}" "${partial_total:-unavailable}"
        return 1
    fi
    if ! sink_text_is e2e-a ";long"; then
        printf 'limit refusal changed the target before output; '
        describe e2e-a
        return 1
    fi

    "$bin/wx-e2e-type" text x >>"$case_dir/type.log" 2>&1 || return 2
    daemon_sees x || return 2
    if ! wait_until 30 sink_text_is e2e-a ";longx"; then
        printf 'input after a refused replacement was not preserved; '
        describe e2e-a
        return 1
    fi
    final_status=$(daemon_status) || return 2
    final_uncertain=$(printf '%s\n' "$final_status" | sed -n 's/^output_uncertain_total=//p')
    final_partial=$(printf '%s\n' "$final_status" | sed -n 's/^output_partial_total=//p')
    if [ "${final_uncertain:-0}" -ne 0 ] || [ "${final_partial:-0}" -ne 0 ]; then
        printf 'typing after a preflight refusal unexpectedly changed output integrity counters'
        return 1
    fi
    describe e2e-a
}

scenario_keystroke_route_refuses_without_consent() {
    previous_mode=$e2e_compatibility_mode
    e2e_compatibility_mode=off
    # Read by route_ready in the compositor session driver.
    # shellcheck disable=SC2034
    e2e_expect_blocked_route=1
    write_config <<'EOF'
[[expansion]]
trigger = ";s"
replacement = "no"
EOF
    result=2
    if start_input_method_case start_sink && expand_in e2e-a "" ";s"; then
        if wait_until 30 refusal_is_reported; then
            status=$(daemon_status)
            case "$status" in
                *"output_uncertain_total=0"*"insertion_assurance=blocked"*"output_refused_total="[1-9]*"output_last_refusal=compatibility-mode-off"*)
                    if sink_text_is e2e-a ";s"; then
                        result=0
                    else
                        result=1
                    fi
                    ;;
                *) result=1 ;;
            esac
        else
            daemon_status >"$case_dir/status-after-refusal.txt" 2>&1 || true
            result=1
        fi
    fi
    e2e_compatibility_mode=$previous_mode
    unset e2e_expect_blocked_route
    describe e2e-a
    return "$result"
}

refusal_is_reported() {
    status=$(daemon_status) || return 1
    case "$status" in
        *"output_uncertain_total=0"*"output_refused_total="[1-9]*"output_last_refusal=compatibility-mode-off"*) return 0 ;;
        *) return 1 ;;
    esac
}

# Start the field and daemon in the order required by this compositor.
# Some compositors activate an input method only when a field (re)enables
# text input, so shared scenarios must also start the daemon first there.
start_input_method_case() {
    if [ "$e2e_input_source" = input-method ] &&
        [ "${e2e_input_method_starts_first:-0}" = 1 ]; then
        start_daemon && "$1" e2e-a || return
    else
        "$1" e2e-a && start_daemon || return
    fi
    if [ "$e2e_input_source" = input-method ]; then
        # A tracker can connect before the sink maps. Wait until its first
        # focused-window update reaches the matcher, or it may reset a trigger
        # halfway through typing.
        wait_until 50 window_context_ready
    fi
}

window_context_ready() {
    daemon_status | grep -Fxq 'window_context_available=true'
}

scenario_input_method_expansion() {
    write_config <<'EOF'
[[expansion]]
trigger = "sig"
replacement = "signature"
EOF
    start_input_method_case start_sink || return 2
    wait_until 50 sink_text_input_active e2e-a || return 2
    expand_in e2e-a "" "sig" || return 2
    if wait_until 50 sink_text_is e2e-a "signature"; then
        result=0
    else
        result=1
        printf '%s; %s' "$(describe e2e-a)" "$(matcher_progress_detail)"
    fi
    describe e2e-a
    return "$result"
}

scenario_input_method_pass_through() {
    # Keys the input method does not handle (here Left) must reach the
    # application through the route's key pass-through, and expansion must
    # still work afterwards.
    write_config <<'EOF'
[[expansion]]
trigger = "sig"
replacement = "signature"
EOF
    start_input_method_case start_sink || return 2
    wait_until 50 sink_text_input_active e2e-a || return 2
    user_types e2e-a "abc" "abc" || return 2
    wait_until 50 sink_text_is e2e-a "abc" || {
        printf 'typed text was not committed: '
        describe e2e-a
        return 1
    }
    "$bin/wx-e2e-type" key Left 2 >>"$case_dir/type.log" 2>&1 || return 2
    if ! wait_until 50 sink_cursor_is e2e-a 1; then
        printf 'Left was not passed through: '
        describe e2e-a
        return 1
    fi
    "$bin/wx-e2e-type" key Left 1 >>"$case_dir/type.log" 2>&1 || return 2
    wait_until 50 sink_cursor_is e2e-a 0 || return 1
    expand_in e2e-a "" "sig" || return 2
    wait_until 50 sink_text_is e2e-a "signatureabc"
    result=$?
    describe e2e-a
    return "$result"
}

# Virtual keyboards that can stay plugged in across several typist commands.
typist_has_sessions() {
    case "${WX_E2E_TYPIST:-}" in
        wlroots | parent) return 0 ;;
        *) return 1 ;;
    esac
}

scenario_input_method_backspace() {
    write_config <<'EOF'
[[expansion]]
trigger = "sig"
replacement = "signature"
EOF
    start_input_method_case start_sink || return 2
    wait_until 50 sink_text_input_active e2e-a || return 2
    if typist_has_sessions; then
        start_typist_session || return 2
        typist_session_command 'keys sik' || return 2
    else
        user_types e2e-a "sik" "sik" || return 2
    fi
    wait_until 30 sink_text_is e2e-a "sik" || return 1
    if [ -n "$typist_session_pid" ]; then
        typist_session_command 'key BackSpace' || return 2
    else
        "$bin/wx-e2e-type" key BackSpace >>"$case_dir/type.log" 2>&1 || return 2
    fi
    wait_until 30 sink_text_is e2e-a "si" || {
        printf 'Backspace was not passed through: '
        describe e2e-a
        printf '; %s' "$(matcher_progress_detail)"
        return 1
    }
    if [ -n "$typist_session_pid" ]; then
        typist_session_command 'keys g' || return 2
        stop_typist_session || return 2
    else
        user_types e2e-a "sig" "g" || return 2
    fi
    if wait_until 50 sink_text_is e2e-a "signature"; then
        result=0
    else
        result=1
        printf '%s; %s' "$(describe e2e-a)" "$(matcher_progress_detail)"
    fi
    describe e2e-a
    return "$result"
}

scenario_input_method_backspace_repeat() {
    write_config <<'EOF'
[[expansion]]
trigger = "sig"
replacement = "signature"
EOF
    start_input_method_case start_sink || return 2
    wait_until 50 sink_text_input_active e2e-a || return 2
    if typist_has_sessions; then
        start_typist_session || return 2
        typist_session_command 'keys sikk' || return 2
    else
        user_types e2e-a "sikk" "sikk" || return 2
    fi
    wait_until 30 sink_text_is e2e-a "sikk" || return 1
    # Keep one real key-down outstanding long enough for compositor repeat;
    # this exercises the transition from locally consumed deletion to
    # pass-through when surrounding text reaches its reported boundary.
    if [ -n "$typist_session_pid" ]; then
        typist_session_command 'hold BackSpace 1200' || return 2
    else
        "$bin/wx-e2e-type" hold BackSpace 1200 >>"$case_dir/type.log" 2>&1 || return 2
    fi
    wait_until 30 sink_text_is e2e-a "" || {
        printf 'held Backspace did not repeat through the surrounding-text boundary: '
        describe e2e-a
        printf '; %s' "$(matcher_progress_detail)"
        return 1
    }
    # Wait until the sink observes the real key-up before starting the next
    # trigger so the repeat transition is complete before expansion begins.
    wait_until 30 sink_keys_released e2e-a || {
        printf 'held Backspace key-up was not delivered before the next trigger: '
        describe e2e-a
        return 1
    }
    if [ -n "$typist_session_pid" ]; then
        typist_session_command 'keys sig' || return 2
        stop_typist_session || return 2
    else
        user_types e2e-a "sig" "sig" || return 2
    fi
    wait_until 50 sink_text_is e2e-a "signature"
    result=$?
    describe e2e-a
    return "$result"
}

scenario_input_method_password_field() {
    write_config <<'EOF'
[[expansion]]
trigger = "sig"
replacement = "signature"
EOF
    start_input_method_case start_password_sink || return 2
    wait_until 50 sink_text_input_active e2e-a || return 2
    expand_in e2e-a "" "sig" || return 2
    wait_until 50 sink_text_is e2e-a "sig"
    result=$?
    describe e2e-a
    return "$result"
}

scenario_input_method_pin_field() {
    write_config <<'EOF'
[[expansion]]
trigger = "sig"
replacement = "signature"
EOF
    start_input_method_case start_pin_sink || return 2
    wait_until 50 sink_text_input_active e2e-a || return 2
    expand_in e2e-a "" "sig" || return 2
    wait_until 50 sink_text_is e2e-a "sig"
    result=$?
    describe e2e-a
    return "$result"
}

# typist_layout N: the host keyboard has the keys of the Nth layout.
typist_layout() {
    layout_variants=
    case "${E2E_LAYOUT:-us}" in
        *:*) layout_variants=${E2E_LAYOUT#*:} ;;
    esac
    layout_names=${E2E_LAYOUT:-us}
    layout_names=${layout_names%%:*}
    WX_E2E_PARENT_LAYOUT="$(printf '%s' "$layout_names" | cut -d, -f"$1"):$(printf '%s' "$layout_variants" | cut -d, -f"$1")"
    export WX_E2E_PARENT_LAYOUT
}

# The layout scenarios E2E_LAYOUT is for, unless the run names others.
run_layout_capture_scenarios() {
    case "$E2E_LAYOUT" in
        *,*) run_scenarios input-method-layout-switch ;;
        de | fr) run_scenarios 'input-method-layout-capture input-method-layout-dead-key' ;;
        *) run_scenarios input-method-layout-dead-key ;;
    esac
}

# Run them where the compositor under test sends a virtual keyboard's keys
# through the input-method grab (wlroots). The typist's keymap then travels
# with its keyboard, so the compositor's own configuration does not matter;
# a layout switch is a keyboard with the other keymap.
run_client_keymap_layout_scenarios() {
    WX_E2E_TYPIST=parent
    WX_E2E_PARENT_DISPLAY="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
    export WX_E2E_TYPIST WX_E2E_PARENT_DISPLAY
    # Both are called by the layout scenarios through run_scenarios.
    # shellcheck disable=SC2329
    compositor_layouts_are() { :; }
    # shellcheck disable=SC2329
    switch_layout() { typist_layout 2; }
    typist_layout 1
    run_layout_capture_scenarios
}

# layout_capture_text LAYOUT: text whose keys move, or need AltGr, there.
layout_capture_text() {
    case "$1" in
        de) printf '%s' 'zy {ä@ß}' ;;
        fr) printf '%s' 'aqwz 12 é@' ;;
        *) return 1 ;;
    esac
}

# Input-method capture decodes the compositor's active layout: ordinary text
# arrives unchanged, and a trigger with moved and AltGr characters matches.
scenario_input_method_layout_capture() {
    layout=${E2E_LAYOUT:-}
    require_layout "$layout" || return 2
    layout_text=$(layout_capture_text "$layout") || {
        printf 'no capture text for layout %s' "${layout:-us}"
        return 2
    }
    printf '[[expansion]]\ntrigger = %s\nreplacement = "expanded"\n' \
        "$(toml_string ";$layout_text")" | write_config
    start_input_method_case start_sink || return 2
    user_types e2e-a "$layout_text " "$layout_text " || return 2
    wait_until 50 sink_text_is e2e-a "$layout_text " || {
        printf 'layout=%s text was not captured exactly: ' "$layout"
        describe e2e-a
        return 1
    }
    expand_in e2e-a "$layout_text " ";$layout_text" || return 2
    wait_until 50 sink_text_is e2e-a "$layout_text expanded"
    result=$?
    printf 'layout=%s ' "$layout"
    describe e2e-a
    return "$result"
}

# A dead key composes through the input method, exactly once, in ordinary
# text and inside a trigger.
scenario_input_method_layout_dead_key() {
    layout=${E2E_LAYOUT:-}
    require_layout "$layout" || return 2
    printf '[[expansion]]\ntrigger = ";rêve"\nreplacement = "expanded"\n' | write_config
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" "rêve ;rêve" || return 2
    wait_until 50 sink_text_is e2e-a "rêve expanded"
    result=$?
    printf 'layout=%s ' "$layout"
    describe e2e-a
    return "$result"
}

# Capture follows a layout switch made while the daemon is running.
scenario_input_method_layout_switch() {
    require_layout us,de:, || return 2
    printf '[[expansion]]\ntrigger = ";zy"\nreplacement = "done"\n' | write_config
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";zy" || return 2
    wait_until 50 sink_text_is e2e-a "done" || {
        printf 'before the switch: '
        describe e2e-a
        return 1
    }
    switch_layout || {
        printf 'could not switch to the second layout'
        return 2
    }
    expand_in e2e-a "done" " ;zy" || return 2
    wait_until 50 sink_text_is e2e-a "done done"
    result=$?
    printf 'us then de: '
    describe e2e-a
    return "$result"
}

scenario_unicode_insertion() {
    # Only claim Unicode insertion when the negotiated production route
    # promises it (direct UTF-8 text or full Unicode). Other routes are
    # reported as unverified; their refusal has its own scenario.
    write_config <<'EOF'
[[expansion]]
trigger = ";unicode"
replacement = "café 東京"
EOF
    start_input_method_case start_sink || return 2
    status=$(daemon_status)
    mode=$(printf '%s\n' "$status" | sed -n 's/^inject_insertion_mode=//p')
    case "$mode:$status" in
        *ei_text*:* | *:*"inject_full_unicode=true"*) ;;
        *)
            printf 'route=%s; full Unicode output not offered' "${mode:-unknown}"
            return 2
            ;;
    esac
    expand_in e2e-a "" ";unicode" || return 2
    wait_until 50 sink_text_is e2e-a "café 東京"
    result=$?
    describe e2e-a
    return "$result"
}

# Whatever the route, each replacement must either arrive exactly or be
# refused before the trigger is erased; a mangled, partial or dropped
# replacement fails. Covers German umlauts, a combining accent, an emoji and
# CJK, so a route without full Unicode is still checked character by
# character instead of being reported as unverified.
scenario_unicode_exact_or_refused() {
    write_config <<'EOF'
[[expansion]]
trigger = ";u1"
replacement = "Grüße"

[[expansion]]
trigger = ";u2"
replacement = "e\u0301"

[[expansion]]
trigger = ";u3"
replacement = "\U0001F44D"

[[expansion]]
trigger = ";u4"
replacement = "東京"

[[expansion]]
trigger = ";u5"
replacement = "ok"

[[expansion]]
trigger = ";u6"
replacement = "\U0001F468\u200D\U0001F469\u200D\U0001F467"

[[expansion]]
trigger = ";u7"
replacement = "\U0001F1EE\U0001F1E9"

[[expansion]]
trigger = ";u8"
replacement = "\U0001F44D\U0001F3FD"

[[expansion]]
trigger = ";u9"
replacement = "مرحبا بالعالم"

[[expansion]]
trigger = ";ua"
replacement = "Terima kasih, sampai jumpa"

[[expansion]]
trigger = ";ub"
replacement = "日本{{cursor}}語"
EOF
    start_input_method_case start_sink || return 2
    uc_text=
    uc_summary=
    # Order matters: after-combining types right after the combining mark
    # (when it was typed), so its exact text proves erasing ";u5" left the
    # mark intact; cursor-cjk runs last because later cases would type at
    # the moved cursor.
    for uc_case_name in umlaut combining after-combining emoji emoji-zwj emoji-flag emoji-skin-tone cjk arabic indonesian cursor-cjk; do
        uc_cursor_check=
        case $uc_case_name in
            umlaut) uc_trigger=';u1' uc_expected='Grüße' ;;
            combining) uc_trigger=';u2' uc_expected=$(printf 'e\314\201') ;;
            after-combining) uc_trigger=';u5' uc_expected='ok' ;;
            emoji) uc_trigger=';u3' uc_expected=$(printf '\360\237\221\215') ;;
            emoji-zwj) uc_trigger=';u6' uc_expected=$(printf '\360\237\221\250\342\200\215\360\237\221\251\342\200\215\360\237\221\247') ;;
            emoji-flag) uc_trigger=';u7' uc_expected=$(printf '\360\237\207\256\360\237\207\251') ;;
            emoji-skin-tone) uc_trigger=';u8' uc_expected=$(printf '\360\237\221\215\360\237\217\275') ;;
            cjk) uc_trigger=';u4' uc_expected='東京' ;;
            arabic) uc_trigger=';u9' uc_expected='مرحبا بالعالم' ;;
            indonesian) uc_trigger=';ua' uc_expected='Terima kasih, sampai jumpa' ;;
            cursor-cjk) uc_trigger=';ub' uc_expected='日本語' uc_cursor_check=1 ;;
        esac
        uc_rejected_before=$(rejected_expansions_total)
        expand_in e2e-a "$uc_text" "$uc_trigger" || return 2
        if ! wait_until 80 unicode_case_settled "$uc_text" "$uc_trigger" "$uc_expected" "$uc_rejected_before"; then
            printf '%s: neither typed exactly nor refused before erasing;%s ' "$uc_case_name" "$uc_summary"
            describe e2e-a
            return 1
        fi
        if sink_text_is e2e-a "$uc_text$uc_expected"; then
            if [ -n "$uc_cursor_check" ] &&
                ! wait_until 10 jq -e '.cursor == (.text | length) - 1' "$case_dir/e2e-a.json" >/dev/null 2>&1; then
                printf '%s: typed, but the cursor is not before the last character;%s ' "$uc_case_name" "$uc_summary"
                describe e2e-a
                return 1
            fi
            uc_text=$uc_text$uc_expected
            uc_summary="$uc_summary $uc_case_name=typed"
        else
            uc_text=$uc_text$uc_trigger
            # Content-free status label naming why the route refused.
            uc_summary="$uc_summary $uc_case_name=refused($(daemon_status | sed -n 's/^output_last_unsupported=//p'))"
        fi
    done
    printf 'exact or refused:%s; ' "$uc_summary"
    describe e2e-a
    return 0
}

# A layout switch racing the injection: the trigger is typed on one layout
# and the switch follows at once, so the route may inject under either.
# Each round must end with the replacement typed exactly (under a layout
# that has ü and ß) or a clean refusal; a character from the wrong layout
# fails.
scenario_layout_change_during_unicode_expansion() {
    require_layout us,de:, || return 2
    printf '[[expansion]]\ntrigger = ";gz"\nreplacement = "Grüße"\n' | write_config
    start_input_method_case start_sink || return 2
    lc_text=
    lc_summary=
    for lc_round in 1 2 3 4; do
        lc_rejected_before=$(rejected_expansions_total)
        expand_in e2e-a "$lc_text" " ;gz" || return 2
        switch_layout || {
            printf 'round %s: could not switch layout;%s ' "$lc_round" "$lc_summary"
            return 2
        }
        if ! wait_until 80 unicode_case_settled "$lc_text " ";gz" "Grüße" "$lc_rejected_before"; then
            printf 'round %s: neither exact nor refused;%s ' "$lc_round" "$lc_summary"
            describe e2e-a
            return 1
        fi
        if sink_text_is e2e-a "$lc_text Grüße"; then
            lc_text="$lc_text Grüße"
            lc_summary="$lc_summary $lc_round=typed"
        else
            lc_text="$lc_text ;gz"
            lc_summary="$lc_summary $lc_round=refused"
        fi
    done
    printf 'exact or refused across switches:%s; ' "$lc_summary"
    describe e2e-a
}

rejected_expansions_total() {
    daemon_status | sed -n 's/^expansions_rejected_total=//p' | grep . || printf '0'
}

# unicode_case_settled BEFORE TRIGGER EXPECTED REJECTED_BEFORE
unicode_case_settled() {
    sink_text_is e2e-a "$1$3" && return 0
    sink_text_is e2e-a "$1$2" && [ "$(rejected_expansions_total)" -gt "$4" ]
}

scenario_unicode_spare_keys_are_reused() {
    # XTEST types characters the layout lacks through a few spare keycodes
    # (at most eight). Nine distinct such characters, then a second snippet,
    # only arrive if WayExpand remaps spares it already owns.
    write_config <<'EOF'
[[expansion]]
trigger = ";nine"
replacement = "漢字日本語中文韓国"

[[expansion]]
trigger = ";more"
replacement = "東京都庁舎"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";nine" || return 2
    wait_until 100 sink_text_is e2e-a "漢字日本語中文韓国" || {
        describe e2e-a
        return 1
    }
    expand_in e2e-a "漢字日本語中文韓国" ";more" || return 2
    wait_until 100 sink_text_is e2e-a "漢字日本語中文韓国東京都庁舎"
    result=$?
    describe e2e-a
    [ "$result" -eq 0 ] || return "$result"
    # A stopped daemon gives every borrowed spare keycode back. Left mapped,
    # they are no longer spare, and after a few restarts XTEST output has
    # none left for characters the layout lacks.
    stop_daemon
    still_mapped=$("$bin/wx-e2e-x11-focus" mapped-unicode "漢字日本語中文韓国東京都庁舎") || return 2
    if [ -n "$still_mapped" ]; then
        printf '; spare keycodes still map after the daemon exited: %s' \
            "$(printf '%s' "$still_mapped" | tr -d '\n')"
        return 1
    fi
    printf '; spare keycodes restored after the daemon exited'
}

# Repeated daemon restarts (E2E_SPARE_RESTARTS, default 10), each with a
# snippet that needs more characters than there are spare keycodes, and a
# normal stop (SIGTERM). Every stop must give every borrowed spare back, or
# a later run has none left and the snippet stops arriving.
scenario_unicode_spare_keys_survive_restarts() {
    write_config <<'EOF'
[[expansion]]
trigger = ";nine"
replacement = "漢字日本語中文韓国"
EOF
    spare_restarts=${E2E_SPARE_RESTARTS:-10}
    # At least one restart, or the run passes without testing anything.
    case "$spare_restarts" in
        '' | *[!0-9]* | 0 | 0*)
            printf 'E2E_SPARE_RESTARTS must be a positive number'
            return 2
            ;;
    esac
    still_mapped=$("$bin/wx-e2e-x11-focus" mapped-unicode "漢字日本語中文韓国") || return 2
    if [ -n "$still_mapped" ]; then
        printf 'spare keycodes already mapped before the first run: %s' \
            "$(printf '%s' "$still_mapped" | tr -d '\n')"
        return 2
    fi
    start_input_method_case start_sink || return 2
    spare_text=
    spare_run=1
    while [ "$spare_run" -le "$spare_restarts" ]; do
        if [ "$spare_run" -gt 1 ]; then
            start_daemon || {
                printf 'run %s: the daemon did not start' "$spare_run"
                return 2
            }
        fi
        expand_in e2e-a "$spare_text" ";nine" || return 2
        spare_text="${spare_text}漢字日本語中文韓国"
        wait_until 100 sink_text_is e2e-a "$spare_text" || {
            printf 'run %s of %s: the snippet did not arrive; ' "$spare_run" "$spare_restarts"
            describe e2e-a
            return 1
        }
        stop_daemon
        still_mapped=$("$bin/wx-e2e-x11-focus" mapped-unicode "漢字日本語中文韓国") || return 2
        if [ -n "$still_mapped" ]; then
            printf 'run %s of %s: spare keycodes still map after the daemon exited: %s' \
                "$spare_run" "$spare_restarts" "$(printf '%s' "$still_mapped" | tr -d '\n')"
            return 1
        fi
        spare_run=$((spare_run + 1))
    done
    printf '%s restarts; every snippet arrived and every stop restored the spare keycodes' "$spare_restarts"
}

# The ninth character reuses the first one's spare keycode. A client that
# stalls for a moment reads the first key late, and must still find the
# character it was typed for.
scenario_unicode_spare_keys_outlast_a_stalled_client() {
    write_config <<'EOF'
[[expansion]]
trigger = ";nine"
replacement = "漢字日本語中文韓国"
EOF
    start_input_method_case start_sink || return 2
    user_types e2e-a ";nine" ";nine" || return 2
    stalled_pid=$(sink_pid e2e-a)
    kill -STOP "$stalled_pid" || return 2
    daemon_sees ";nine"
    sleep 0.6
    kill -CONT "$stalled_pid" || return 2
    wait_until 100 sink_text_is e2e-a "漢字日本語中文韓国"
    result=$?
    describe e2e-a
    return "$result"
}

# Enough distinct characters that waiting for spare keycodes takes longer
# than the output deadline of an unpaced backend (5 s).
scenario_unicode_long_snippet_completes() {
    long_text="一二三四五六七八九十百千万上下左右大小山川田人口手足目耳火水木金土日月年春夏秋冬東西南北京都府県市町村道駅車電話空海花鳥"
    write_config <<EOF
[[expansion]]
trigger = ";long"
replacement = "$long_text"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";long" || return 2
    wait_until 250 sink_text_is e2e-a "$long_text"
    result=$?
    describe e2e-a
    return "$result"
}

scenario_word_boundary_reinserts_delimiter() {
    write_config <<'EOF'
[[expansion]]
trigger = "btw"
replacement = "OK"
match_mode = "word-boundary"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" "so btw " || return 2
    if wait_until 30 sink_text_is e2e-a "so OK "; then
        result=0
    else
        result=1
        printf '%s; %s' "$(describe e2e-a)" "$(matcher_progress_detail)"
        return "$result"
    fi
    describe e2e-a
    return "$result"
}

scenario_cursor_placement() {
    write_config <<'EOF'
[[expansion]]
trigger = ";t"
replacement = "a{{cursor}}b"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";t" || return 2
    wait_until 30 sink_text_is e2e-a "ab" &&
        wait_until 10 sink_cursor_is e2e-a 1
    result=$?
    describe e2e-a
    return "$result"
}

scenario_cursor_placeholder_fails_closed() {
    write_config <<'EOF'
[[expansion]]
trigger = ";t"
replacement = "a{{cursor}}b"
EOF
    start_input_method_case start_sink || return 2
    status=$(daemon_status) || return 2
    if [ "$(status_field "$status" inject_cursor_reposition)" = true ]; then
        expand_in e2e-a "" ";t" || return 2
        if ! wait_until 30 sink_text_is e2e-a "ab" ||
            ! wait_until 10 sink_cursor_is e2e-a 1; then
            describe e2e-a
            return 1
        fi
        describe e2e-a
        return 0
    fi

    # Input-method-v2 can atomically replace text but cannot move the cursor
    # within committed text. Its correct behavior is a clean refusal before
    # deletion; test that safety contract instead of requiring an impossible
    # cursor operation from this route.
    expand_in e2e-a "" ";t" || return 2
    wait_until 30 expansion_rejection_reported || {
        printf 'route lacks cursor movement but did not report a clean refusal; '
        describe e2e-a
        return 1
    }
    if ! sink_text_is e2e-a ";t"; then
        printf 'unsupported cursor placement changed the field; '
        describe e2e-a
        return 1
    fi
    printf 'input-method-v2 cannot reposition cursor; trigger preserved after preflight refusal'
}

scenario_multiline_replacement() {
    write_config <<'EOF'
[[expansion]]
trigger = ";m"
replacement = "x\ny"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";m" || return 2
    expected=$(printf 'x\ny')
    wait_until 50 sink_text_is e2e-a "$expected"
    result=$?
    describe e2e-a
    return "$result"
}

scenario_unreachable_character_is_refused() {
    # KWin's EIS offers no ei_text, and its default US layout has no key for
    # "é". WayExpand must refuse before it erases anything rather than type
    # something else. (The wlroots route types it through its own keymap, so
    # Sway runs unicode-insertion instead.)
    write_config <<'EOF'
[[expansion]]
trigger = ";cafe"
replacement = "café"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";cafe" || return 2
    sleep 1.5
    sink_text_is e2e-a ";cafe" || {
        describe e2e-a
        return 1
    }
    describe e2e-a
    printf '; '
    recovery_copies_refused_snippet "café"
}

# recovery_copies_refused_snippet EXPECTED: after a refusal, the daemon must
# list the snippet for `wayexpand recovery`, copy it to the clipboard on
# request, and retire it once the copy is confirmed.
recovery_copies_refused_snippet() {
    rc_status=$("$app_bin/wayexpand" recovery status --json 2>&1) || {
        printf 'recovery status failed: %s' "$rc_status"
        return 1
    }
    printf '%s' "$rc_status" | jq -e '.items[0].reason == "character" and .items[0].snippet == true and .persisted == false' >/dev/null || {
        printf 'the refused snippet was not kept for recovery: %s' "$rc_status"
        return 1
    }
    [ -x "$bin/wx-e2e-secret-clip" ] || {
        printf 'recovery listed; clipboard check skipped (wx-e2e-secret-clip unavailable)'
        return 0
    }
    if ! "$app_bin/wayexpand" recovery copy-snippet >>"$case_dir/recovery.log" 2>&1; then
        printf 'recovery copy-snippet failed: %s' "$(tail -n 1 "$case_dir/recovery.log")"
        return 1
    fi
    rc_copied=$("$bin/wx-e2e-secret-clip" --read 2>>"$case_dir/recovery.log")
    [ "$rc_copied" = "$1" ] || {
        printf 'clipboard holds %s bytes, not the refused snippet' "$(printf '%s' "$rc_copied" | wc -c)"
        return 1
    }
    rc_status=$("$app_bin/wayexpand" recovery status --json 2>&1)
    printf '%s' "$rc_status" | jq -e '.items | map(select(.snippet)) | length == 0' >/dev/null || {
        printf 'the copied snippet was not retired: %s' "$rc_status"
        return 1
    }
    printf 'refused snippet listed, copied exactly, then retired'
}

# --- keyboard layouts ---------------------------------------------------
# Each runs in a session started with that layout (E2E_LAYOUT, as
# LAYOUTS[:VARIANTS]); the session driver defines compositor_layouts_are
# LAYOUTS (the compositor reports exactly these layouts) and switch_layout
# (advance to the next configured layout). Each expects exact output: a
# layout-dependent route must type the replacement with the active keymap
# or refuse before erasing anything; anything else is a failure.

# require_layout LAYOUTS[:VARIANTS]
require_layout() {
    if [ "${E2E_LAYOUT:-}" != "$1" ]; then
        printf 'needs a session started with --layout %s' "$1"
        return 1
    fi
    command -v compositor_layouts_are >/dev/null 2>&1 || {
        printf 'this session cannot confirm the compositor keyboard layout'
        return 1
    }
    wait_until 50 compositor_layouts_are "${1%%:*}" || {
        printf 'the compositor did not report the %s layout' "${1%%:*}"
        return 1
    }
}

# expect_layout_output SINK TEXT_BEFORE_EXPANSION EXPECTED: the replacement
# appeared exactly (0), the route refused and left the text untouched (2),
# or anything else (1).
expect_layout_output() {
    if wait_until 80 sink_text_is "$1" "$3"; then
        return 0
    fi
    if sink_text_is "$1" "$2" && expansion_rejection_reported; then
        # Both labels are content-free status values.
        status=$(daemon_status)
        printf 'route refused (%s/%s); ' \
            "$(printf '%s\n' "$status" | sed -n 's/^output_last_unsupported=//p')" \
            "$(printf '%s\n' "$status" | sed -n 's/^output_last_refusal=//p')"
        return 2
    fi
    return 1
}

# toml_string TEXT: TEXT as a TOML basic string.
toml_string() {
    printf '"%s"' "$(printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g')"
}

# layout_case LAYOUTS[:VARIANTS] REPLACEMENT [TRIGGER]
layout_case() {
    require_layout "$1" || return 2
    case_trigger=${3:-";lt"}
    printf '[[expansion]]\ntrigger = %s\nreplacement = %s\n' \
        "$(toml_string "$case_trigger")" "$(toml_string "$2")" | write_config
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" "$case_trigger" || {
        printf 'the typist could not type the trigger on %s; ' "$1"
        describe e2e-a
        return 2
    }
    expect_layout_output e2e-a "$case_trigger" "$2"
    result=$?
    printf 'layout=%s ' "$1"
    describe e2e-a
    return "$result"
}

# expect_layout_refusal SINK TEXT_BEFORE_EXPANSION: the route refused and
# left the text exactly as it was.
expect_layout_refusal() {
    sleep 1.5
    if sink_text_is "$1" "$2" && expansion_rejection_reported; then
        return 0
    fi
    return 1
}

# layout_refusal_case LAYOUTS[:VARIANTS] REPLACEMENT [TRIGGER]
layout_refusal_case() {
    require_layout "$1" || return 2
    case_trigger=${3:-";lt"}
    printf '[[expansion]]\ntrigger = %s\nreplacement = %s\n' \
        "$(toml_string "$case_trigger")" "$(toml_string "$2")" | write_config
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" "$case_trigger" || {
        printf 'the typist could not type the trigger on %s; ' "$1"
        describe e2e-a
        return 2
    }
    expect_layout_refusal e2e-a "$case_trigger"
    result=$?
    printf 'layout=%s refusal expected; ' "$1"
    describe e2e-a
    return "$result"
}

# Letters that move between US and German, and ASCII symbols that German
# reaches only through AltGr (level 3).
scenario_layout_de_altgr_ascii() {
    layout_case de 'zy@{}[]|~\ Zy'
}

# "^" and "`" exist only as dead keys on the German layout, so a keystroke
# route cannot type them without composing; it must refuse rather than leave
# a stray accent. (If a later route composes them exactly, change this to
# layout_case and update docs/SUPPORT_MATRIX.md.)
scenario_layout_de_dead_key_only_ascii_is_refused() {
    layout_refusal_case de 'a^b`c'
}

# Non-ASCII letters and symbols the active layout reaches directly, including
# through AltGr (€), are typed exactly on a layout-checked keystroke route.
scenario_layout_de_umlauts() {
    layout_case de "Grüße, äöü ÄÖÜ ß €"
}

# "ê" is reachable only through a dead key on the German layout; the route
# refuses it rather than composing.
scenario_layout_de_dead_key_letter_is_refused() {
    layout_refusal_case de "rêve"
}

# AZERTY moves letters and puts digits on the shifted level.
scenario_layout_fr_azerty() {
    layout_case fr "azqwm AZQWM 1234 !?;: éèàçù"
}

# us(altgr-intl) makes ' " ` ~ and ^ dead keys on the base level.
scenario_layout_altgr_intl_dead_keys() {
    layout_case us:altgr-intl 'don'"'"'t "say" ~^`'
}

# us(altgr-intl) reaches accented letters through AltGr.
scenario_layout_altgr_intl_accents() {
    layout_case us:altgr-intl "äéñßøå ¡¿"
}

# us(intl), "US International with dead keys", is the common choice for
# typing accents on a US keyboard. Its base-level ' " ` ~ and ^ are dead
# keys, so everyday text such as "don't" must still arrive exactly.
scenario_layout_us_intl_punctuation() {
    layout_case us:intl 'don'"'"'t "say" ~^`'
}

# us(intl) reaches common accented letters through AltGr.
scenario_layout_us_intl_accents() {
    layout_case us:intl "äéñßøå ¡¿"
}

# A non-Latin layout types its own script and the punctuation and digits it
# has. The trigger avoids Latin letters, which this layout cannot type.
scenario_layout_ru_cyrillic() {
    layout_case ru "Привет, мир 1;2" ";12"
}

# ...and refuses Latin letters instead of typing whatever shares the key.
scenario_layout_ru_latin_is_refused() {
    layout_refusal_case ru "hello" ";12"
}

# Two configured layouts: the route must learn the active group from the
# compositor, type correctly in it, and follow a switch while running.
scenario_layout_multi_layout_switch() {
    require_layout us,de:, || return 2
    printf '[[expansion]]\ntrigger = ";zq"\nreplacement = "zany quiz"\n' | write_config
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";zq" || return 2
    expect_layout_output e2e-a ";zq" "zany quiz"
    first=$?
    printf 'us: '
    describe e2e-a
    [ "$first" -eq 0 ] || return "$first"
    switch_layout || {
        printf '; could not switch to the second layout'
        return 2
    }
    expand_in e2e-a "zany quiz" " ;zq" || {
        printf '; the typist could not type after the switch; '
        describe e2e-a
        return 2
    }
    expect_layout_output e2e-a "zany quiz ;zq" "zany quiz zany quiz"
    second=$?
    printf '; after switch to de: '
    describe e2e-a
    return "$second"
}

scenario_app_filter_follows_focus() {
    write_config <<'EOF'
[[expansion]]
trigger = ";o"
replacement = "A"
app_filter = ["e2e-a"]
EOF
    start_sink e2e-a && start_sink e2e-b && start_daemon || return 2
    activate e2e-b || return 2
    wait_until 30 focused_app_is e2e-b || {
        printf 'WayExpand tracker did not confirm B after activation; '
        describe e2e-b
        return 1
    }
    expand_in e2e-b "" ";o" || return 2
    sleep 1.5
    if ! sink_text_is e2e-b ";o"; then
        printf 'expanded in B: '
        describe e2e-b
        return 1
    fi
    af_grabs=$(input_method_grabs)
    activate e2e-a || return 2
    wait_until 30 focused_app_is e2e-a || {
        printf 'WayExpand tracker did not confirm A after activation; '
        describe e2e-a
        return 1
    }
    # Typed after the move to A settled, including A's keyboard grab.
    await_input_method_grab "$af_grabs" e2e-a || return 1
    expand_in e2e-a "" ";o" || return 2
    wait_until 30 sink_text_is e2e-a "A"
    result=$?
    printf 'A: %s; B: %s' "$(describe e2e-a)" "$(describe e2e-b)"
    return "$result"
}

# Randomized focus changes between two sinks, A (e2e-a) and B (e2e-b), with
# a snippet scoped to A (";o") and an unscoped one (";g"). Each round is
# drawn from a seeded generator (E2E_FOCUS_STRESS_SEED reproduces a run;
# the seed is printed) and is one of:
#
# - stable: typed only after the compositor and WayExpand's tracker both
#   report the new focus. The outcome is fixed: ";g" must expand, ";o"
#   must expand in A and must not in B.
# - transition: typed 0-299 ms after the compositor moved focus, before the
#   tracker may have caught up. Exact expansion or an untouched trigger are
#   both acceptable and counted separately, except that ";o" must never
#   expand in B.
#
# Every round fails at once on output in the other sink (wrong target),
# text that is neither the replacement nor the trigger (partial output),
# or an acknowledged expansion that left the trigger unchanged. The one
# exception: in a transition round, the input method may drop the end of
# the trigger at the focus boundary, which the daemon must have counted.
# E2E_FOCUS_STRESS_ROUNDS sets the number of rounds (default 12).
scenario_focus_transition_stress() {
    focus_transition_stress follows
}

# For trackers that withhold the application ID (COSMIC): ";o" must stay
# unexpanded in both sinks, and stable rounds wait for the tracker to
# report the withheld identity instead of the app ID.
scenario_focus_transition_stress_withheld_identity() {
    focus_transition_stress withheld
}

# fs_next: advance the generator (a 31-bit LCG) and set fs_random.
fs_next() {
    fs_state=$(((fs_state * 1103515245 + 12345) % 2147483648))
    fs_random=$((fs_state / 65536))
}

# focus_transition_stress follows|withheld
focus_transition_stress() {
    fs_identity=$1
    write_config <<'EOF'
[[expansion]]
trigger = ";o"
replacement = "A"
app_filter = ["e2e-a"]

[[expansion]]
trigger = ";g"
replacement = "G"
EOF
    start_sink e2e-a && start_sink e2e-b && start_daemon || return 2
    fs_seed=${E2E_FOCUS_STRESS_SEED:-$(od -An -N2 -tu2 /dev/urandom | tr -d ' ')}
    case $fs_seed in
        '' | *[!0-9]*)
            printf 'E2E_FOCUS_STRESS_SEED must be a non-negative integer'
            return 2
            ;;
    esac
    fs_state=$fs_seed
    printf 'seed=%s ' "$fs_seed"
    printf 'seed=%s identity=%s\n' "$fs_seed" "$fs_identity" >"$case_dir/rounds.log"
    fs_acks_before=$(settled_status_counter expansion_output_acknowledgements_total) || {
        printf 'daemon status reports no expansion_output_acknowledgements_total; '
        return 2
    }
    fs_discards_before=$(status_counter input_method_boundary_discarded_key_presses_total) || {
        printf 'daemon status reports no input_method_boundary_discarded_key_presses_total; '
        return 2
    }
    fs_text_a=
    fs_text_b=
    fs_previous_sink=
    # The sink started last already has focus, and on the input method route
    # its keyboard grab, before round 1. Activating it again changes nothing,
    # so a round 1 in that sink must not wait for a new grab.
    await_input_method_grab 0 e2e-b || return 1
    for fs_sink in e2e-a e2e-b; do
        if sink_focused "$fs_sink"; then
            fs_previous_sink=$fs_sink
        fi
    done
    fs_round=0
    fs_rounds=${E2E_FOCUS_STRESS_ROUNDS:-12}
    fs_stable=0
    fs_transition_expanded=0
    fs_transition_closed=0
    fs_transition_dropped=0
    while [ "$fs_round" -lt "$fs_rounds" ]; do
        fs_round=$((fs_round + 1))
        fs_next
        if [ $((fs_random % 2)) -eq 0 ]; then
            fs_sink=e2e-a fs_other=e2e-b fs_before=$fs_text_a fs_other_text=$fs_text_b
        else
            fs_sink=e2e-b fs_other=e2e-a fs_before=$fs_text_b fs_other_text=$fs_text_a
        fi
        if [ $((fs_random / 2 % 2)) -eq 0 ]; then
            fs_trigger=';o' fs_replacement=A
        else
            fs_trigger=';g' fs_replacement=G
        fi
        if [ $((fs_random / 4 % 2)) -eq 0 ]; then
            fs_phase=stable
        else
            fs_phase=transition
        fi
        fs_next
        fs_delay=$(printf '0.%03d' $((fs_random % 300)))
        # What this round may produce: must-expand, must-not, or either.
        if [ "$fs_trigger" = ';o' ] &&
            { [ "$fs_sink" = e2e-b ] || [ "$fs_identity" = withheld ]; }; then
            fs_expect=must-not
        elif [ "$fs_phase" = stable ]; then
            fs_expect=must-expand
        else
            fs_expect=either
        fi
        fs_grabs=$(input_method_grabs)
        activate "$fs_sink" || return 2
        # Typing before the compositor moved keyboard focus would test the
        # harness, not WayExpand.
        wait_until 30 sink_focused "$fs_sink" || {
            printf 'round %s: compositor did not focus %s; ' "$fs_round" "$fs_sink"
            return 2
        }
        if [ "$fs_phase" = stable ] && [ "$e2e_input_source" = input-method ] &&
            [ "$fs_sink" != "${fs_previous_sink:-}" ]; then
            # A stable round means the user typed after focus settled. On
            # the input method route that includes the new activation's
            # keyboard grab: keys typed before it reach the field directly,
            # and a trigger split across that boundary cannot match.
            wait_until 30 input_method_grabs_exceed "$fs_grabs" || {
                printf 'round %s: the input method never grabbed the keyboard for %s; ' \
                    "$fs_round" "$fs_sink"
                describe "$fs_sink"
                return 1
            }
        fi
        fs_previous_sink=$fs_sink
        if [ "$fs_phase" = stable ]; then
            if [ "$fs_identity" = withheld ]; then
                fs_settled=focused_app_unavailable
                wait_until 30 focused_app_unavailable
            else
                fs_settled="focused_app_is $fs_sink"
                wait_until 30 focused_app_is "$fs_sink"
            fi || {
                printf 'round %s: WayExpand tracker did not settle (%s); ' "$fs_round" "$fs_settled"
                describe "$fs_sink"
                return 1
            }
            fs_label="round $fs_round (stable, $fs_sink $fs_trigger)"
        else
            sleep "$fs_delay"
            fs_label="round $fs_round (transition, $fs_sink $fs_trigger after ${fs_delay}s)"
        fi
        expand_in "$fs_sink" "$fs_before" "$fs_trigger" || {
            # Typed text that reached neither field is a harness problem; in
            # the other field it would be the compositor's routing.
            printf '%s: the typed trigger did not appear; A: %s; B: %s' "$fs_label" \
                "$(describe e2e-a)" "$(describe e2e-b)"
            return 2
        }
        # Give a slow expansion time to land, then let any late, misdirected
        # output show up.
        wait_until 15 sink_text_is "$fs_sink" "$fs_before$fs_replacement" || true
        sleep 0.3
        if ! sink_text_is "$fs_other" "$fs_other_text"; then
            printf '%s: wrong target, the other field changed; A: %s; B: %s' \
                "$fs_label" "$(describe e2e-a)" "$(describe e2e-b)"
            return 1
        fi
        fs_acks_after=$(settled_status_counter expansion_output_acknowledgements_total) || {
            printf 'daemon status reports no expansion_output_acknowledgements_total; '
            return 2
        }
        fs_acks=$((fs_acks_after - fs_acks_before))
        fs_acks_before=$fs_acks_after
        fs_discards_after=$(status_counter input_method_boundary_discarded_key_presses_total) || {
            printf 'daemon status reports no input_method_boundary_discarded_key_presses_total; '
            return 2
        }
        fs_discards=$((fs_discards_after - fs_discards_before))
        fs_discards_before=$fs_discards_after
        if sink_text_is "$fs_sink" "$fs_before$fs_replacement"; then
            fs_outcome=expanded
        elif sink_text_is "$fs_sink" "$fs_before$fs_trigger"; then
            fs_outcome=unchanged
        elif [ "$fs_phase" = transition ] && [ "$fs_discards" -gt 0 ] &&
            { sink_text_is "$fs_sink" "$fs_before" ||
                sink_text_is "$fs_sink" "$fs_before${fs_trigger%?}"; }; then
            # The input method drops keys it still holds when the field
            # changes, so text typed for one field never reaches another; the
            # daemon counts each drop. Typing right after a focus change can
            # lose the end of the trigger that way. That fails closed, and is
            # accepted only when the counter moved in this round.
            fs_outcome=dropped
        else
            fs_outcome=partial
        fi
        printf '%s expect=%s outcome=%s acks=%s discards=%s\n' "$fs_label" "$fs_expect" \
            "$fs_outcome" "$fs_acks" "$fs_discards" >>"$case_dir/rounds.log"
        case $fs_outcome:$fs_expect in
            dropped:*)
                if [ "$fs_acks" -gt 0 ]; then
                    printf '%s: output acknowledged but typed keys were dropped; ' "$fs_label"
                    describe "$fs_sink"
                    return 1
                fi
                fs_after=$(sink_field "$fs_sink" text)
                ;;
            partial:*)
                printf '%s: partial output, neither replaced nor left intact; ' "$fs_label"
                describe "$fs_sink"
                return 1
                ;;
            unchanged:*)
                if [ "$fs_acks" -gt 0 ]; then
                    printf '%s: output acknowledged but the trigger is unchanged; ' "$fs_label"
                    describe "$fs_sink"
                    return 1
                fi
                if [ "$fs_expect" = must-expand ]; then
                    printf '%s: eligible app with settled focus did not expand; ' "$fs_label"
                    describe "$fs_sink"
                    return 1
                fi
                fs_after=$fs_before$fs_trigger
                ;;
            expanded:must-not)
                printf '%s: scoped snippet expanded where it must not; ' "$fs_label"
                describe "$fs_sink"
                return 1
                ;;
            expanded:*)
                fs_after=$fs_before$fs_replacement
                ;;
        esac
        if [ "$fs_phase" = stable ]; then
            fs_stable=$((fs_stable + 1))
        elif [ "$fs_outcome" = expanded ]; then
            fs_transition_expanded=$((fs_transition_expanded + 1))
        elif [ "$fs_outcome" = dropped ]; then
            fs_transition_dropped=$((fs_transition_dropped + 1))
        else
            fs_transition_closed=$((fs_transition_closed + 1))
        fi
        if [ "$fs_sink" = e2e-a ]; then
            fs_text_a=$fs_after
        else
            fs_text_b=$fs_after
        fi
    done
    printf '%s rounds: %s stable as required; transition: %s expanded, %s failed closed' \
        "$fs_rounds" "$fs_stable" "$fs_transition_expanded" "$fs_transition_closed"
    if [ "$fs_transition_dropped" -gt 0 ]; then
        printf ', %s dropped keys at the focus boundary' "$fs_transition_dropped"
    fi
    # A run with no stable round proves nothing about required outcomes.
    if [ "$fs_stable" -eq 0 ]; then
        printf '; no stable round drawn (choose another seed or more rounds)'
        return 2
    fi
    return 0
}

# status_counter NAME: a numeric daemon status field. Fails, printing
# nothing, when the field is missing, so a misspelt name cannot pass as 0.
status_counter() {
    daemon_status | sed -n "s/^$1=\\([0-9][0-9]*\\)$/\\1/p" | grep .
}

# settled_status_counter NAME: the counter once everything before the call
# is published. The daemon republishes counters at most once a second, so
# reads closer together than that can agree on a stale value.
settled_status_counter() {
    sleep 1.2
    status_counter "$1"
}

scenario_app_filter_fails_closed() {
    # The filter names another application. The focused app must not receive
    # the expansion, even when the window tracker is connected and reports it.
    # This exercises the production fail-closed filter decision rather than
    # relying on a test-only absence of the tracker.
    write_config <<'EOF'
[[expansion]]
trigger = ";o"
replacement = "A"
app_filter = ["e2e-b"]
EOF
    start_input_method_case start_sink || return 2
    activate e2e-a || return 2
    expand_in e2e-a "" ";o" || return 2
    sleep 1.5
    sink_text_is e2e-a ";o"
    result=$?
    describe e2e-a
    return "$result"
}

scenario_app_filter_withheld_identity() {
    # For compositors whose tracker cannot tie keyboard focus to the
    # activated window (COSMIC), the tracker withholds the application ID.
    # Prove tracking and ordinary matching work in this same app before
    # checking that app-scoped matching fails closed.
    write_config <<'EOF'
[[expansion]]
trigger = ";u"
replacement = "U"

[[expansion]]
trigger = ";o"
replacement = "A"
app_filter = ["e2e-a"]
EOF
    start_input_method_case start_sink || return 2
    activate e2e-a || return 2
    wait_until 30 focused_app_unavailable || {
        printf 'COSMIC tracker did not report connected with withheld app identity; '
        describe e2e-a
        "$app_bin/wayexpand" debug --focused-app-id --json 2>/dev/null \
            >"$case_dir/focus-debug.json" || true
        daemon_status >"$case_dir/focus-status.txt" || true
        return 1
    }
    expand_in e2e-a "" ";u" || return 2
    wait_until 30 sink_text_is e2e-a "U" || {
        printf 'unscoped positive control failed; '
        describe e2e-a
        return 1
    }
    # Keep the positive control's text: the harness's typing helper cannot
    # send key events on COSMIC, so the field cannot be cleared.
    expand_in e2e-a "U" ";o" || return 2
    sleep 1.5
    sink_text_is e2e-a "U;o"
    result=$?
    describe e2e-a
    return "$result"
}

scenario_layer_shell_focus_identity() {
    # A mapped panel must not disturb identity, but a keyboard-interactive
    # layer must invalidate the normal-window snapshot. Exercise the actual
    # compositor layer-shell protocol and the daemon's production tracker.
    write_config <<'EOF'
[[expansion]]
trigger = ";o"
replacement = "A"
app_filter = ["e2e-a"]
EOF
    start_input_method_case start_sink || return 2
    activate e2e-a || return 2
    wait_until 30 focused_app_is e2e-a || return 2

    start_layer_surface none || {
        printf 'non-interactive layer did not map; '
        return 2
    }
    if [ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] &&
        ! hyprland_can_classify_layer_interactivity; then
        # Older Hyprland and legacy configs cannot report the layer's
        # keyboard-interactivity property. The production tracker must fail
        # closed for every mapped layer on that path.
        wait_until 30 focused_app_unavailable || {
            printf 'legacy Hyprland layer fallback retained stale identity; '
            return 1
        }
        layer_result='legacy fallback cleared identity conservatively'
    else
        wait_until 30 focused_app_is e2e-a || {
            printf 'non-interactive layer cleared identity; '
            return 1
        }
        layer_result='non-interactive layer preserved identity'
    fi
    stop_layer_surface

    start_layer_surface exclusive || {
        printf 'keyboard-interactive layer did not map; '
        return 2
    }
    wait_until 30 focused_app_unavailable || {
        printf 'keyboard-interactive layer left stale identity available; '
        return 1
    }
    stop_layer_surface
    wait_until 30 focused_app_is e2e-a || {
        {
            printf '%s\n' 'activewindow:'
            hyprctl -j activewindow
            printf '%s\n' 'layers:'
            hyprctl -j layers
            printf '%s\n' 'layer interactivity:'
            hyprctl repl "return (function() for _, layer in ipairs(hl.get_layers()) do if layer.mapped then print(layer.namespace, layer.keyboard_interactivity) end end return 'done' end)()"
            printf '%s\n' 'WayExpand focus:'
            "$app_bin/wayexpand" debug --focused-app-id --json
        } >"$case_dir/layer-close-state.log" 2>&1
        printf 'identity did not recover after the layer closed; '
        return 1
    }
    printf '%s; exclusive layer cleared identity and closure restored it' "$layer_result"
}

slow_command_config() {
    write_config <<'EOF'
[[expansion]]
trigger = ";slow"
replacement = ""
[expansion.command]
program = "/bin/sh"
args = ["-c", "sleep 1.5; printf ok"]
timeout_ms = 5000
EOF
}

scenario_command_expansion_completes() {
    # Control for the two focus scenarios below: with focus left alone, the
    # same slow command does replace its trigger. Without this, "nothing
    # was typed" could pass merely because commands never type anything.
    slow_command_config
    start_input_method_case start_sink || return 2
    activate e2e-a || return 2
    sleep 0.5
    expand_in e2e-a "" ";slow" || return 2
    wait_until 50 sink_text_is e2e-a "ok"
    result=$?
    describe e2e-a
    return "$result"
}

scenario_focus_change_during_expansion() {
    # The trigger is typed in A and its command is still running when focus
    # moves to B. Nothing may be typed into B, and A must not be erased.
    slow_command_config
    start_sink e2e-a && start_sink e2e-b && start_daemon || return 2
    activate e2e-a || return 2
    sleep 0.5
    expand_in e2e-a "" ";slow" || return 2
    activate e2e-b || return 2
    sleep 3
    if sink_text_is e2e-a ";slow" && sink_text_is e2e-b ""; then
        result=0
    else
        result=1
    fi
    printf 'A: %s; B: %s' "$(describe e2e-a)" "$(describe e2e-b)"
    return "$result"
}

scenario_target_closes_during_expansion() {
    # A closes while its expansion's command runs, so focus falls to B.
    slow_command_config
    start_sink e2e-b && start_input_method_case start_sink || return 2
    activate e2e-a || return 2
    sleep 0.5
    expand_in e2e-a "" ";slow" || return 2
    kill "$(sink_pid e2e-a)" 2>/dev/null
    wait_until 30 sink_focused e2e-b || activate e2e-b || true
    sleep 3
    if ! daemon_alive; then
        printf 'daemon exited'
        return 1
    fi
    sink_text_is e2e-b ""
    result=$?
    printf 'B: %s' "$(describe e2e-b)"
    return "$result"
}

scenario_config_reload() {
    write_config <<'EOF'
[[expansion]]
trigger = ";r"
replacement = "a"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";r" || return 2
    wait_until 30 sink_text_is e2e-a "a" || {
        describe e2e-a
        return 1
    }
    write_config <<'EOF'
[[expansion]]
trigger = ";r"
replacement = "b"
EOF
    # The watcher debounces for 100 ms and rebuilds off the reactor.
    sleep 1.5
    expand_in e2e-a "a" ";r" || return 2
    wait_until 30 sink_text_is e2e-a "ab"
    result=$?
    describe e2e-a
    return "$result"
}

scenario_daemon_restart() {
    write_config <<'EOF'
[[expansion]]
trigger = ";s"
replacement = "Thanks"
EOF
    start_input_method_case start_sink || return 2
    expand_in e2e-a "" ";s" || return 2
    wait_until 30 sink_text_is e2e-a "Thanks" || {
        describe e2e-a
        return 1
    }
    kill -9 "$daemon_pid" 2>/dev/null
    wait "$daemon_pid" 2>/dev/null
    exec 3>&-
    daemon_pid=
    start_daemon || return 2
    expand_in e2e-a "Thanks" ";s" || return 2
    wait_until 30 sink_text_is e2e-a "ThanksThanks"
    result=$?
    describe e2e-a
    return "$result"
}

# --- lifecycle soak -----------------------------------------------------
# Repeats lifecycle events against the real output route for
# E2E_SOAK_SECONDS (default 90) and checks the exact target text after each
# one: no lost or extra output, no stale expansion replayed after a
# disconnect, and no stuck modifier (an ordinary key typed after every
# expansion must arrive unchanged). Output revocation needs a session
# driver that defines revoke_output and restore_output.
#
# E2E_SOAK_RESTART_EVERY (default 1) restarts the daemon every Nth cycle;
# 0 never restarts it, so one daemon runs the whole soak and its memory
# growth is measured: resident memory may grow by at most
# E2E_SOAK_MAX_RSS_GROWTH_KIB (default 65536) after the first cycle.

status_field() {
    printf '%s\n' "$1" | sed -n "s/^$2=//p"
}

# soak_check SINK EXPECTED EVENT: wait for SINK to show EXPECTED exactly.
soak_check() {
    if wait_until 50 sink_text_is "$1" "$2"; then
        return 0
    fi
    printf 'cycle %s, after %s: expected %s; ' "$soak_cycle" "$3" \
        "$(printf '%s' "$2" | sed -n l | tr -d '\n')"
    describe "$1"
    return 1
}

# soak_expand SINK EVENT: type the trigger in SINK, expect the current
# replacement, then type an ordinary key and expect it unchanged.
soak_expand() {
    var=soak_text_$(printf '%s' "$1" | tr - _)
    eval "before=\$$var"
    expand_in "$1" "$before" ";s" || {
        printf 'cycle %s, %s: the typist could not type the trigger; ' "$soak_cycle" "$2"
        describe "$1"
        return 2
    }
    soak_check "$1" "$before$soak_replacement" "$2" || return 1
    user_types "$1" "$before${soak_replacement}k" "k" || {
        printf 'cycle %s, after %s: an ordinary key did not arrive unchanged (stuck key?); ' \
            "$soak_cycle" "$2"
        describe "$1"
        return 1
    }
    daemon_sees "k"
    eval "$var=\"\$before\${soak_replacement}k\""
    soak_events=$((soak_events + 1))
}

soak_config() {
    printf '[[expansion]]\ntrigger = ";s"\nreplacement = "%s"\n' "$soak_replacement" | write_config
}

# Close the target windows but keep the daemon running.
soak_close_sinks() {
    for pid in $sink_pids; do
        kill "$pid" 2>/dev/null || true
    done
    for pid in $sink_pids; do
        wait "$pid" 2>/dev/null || true
    done
    sink_pids=
}

config_generation_changed_from() {
    status=$(daemon_status) || return 1
    schema=$(status_field "$status" status_schema)
    generation=$(status_field "$status" config_generation)
    state=$(status_field "$status" config_state)
    [ -n "$schema" ] || return 1
    [ "$state" = ok ] || return 1
    case "$generation" in
        ''|*[!0-9]*) return 1 ;;
    esac
    [ "$generation" != "$1" ]
}

output_reconnected_since() {
    [ "$(status_field "$(daemon_status)" output_reconnect_total)" -gt "$1" ] && daemon_ready
}

soak_open_sinks() {
    start_sink e2e-a && start_sink e2e-b || return 1
    # Read through eval in soak_expand.
    # shellcheck disable=SC2034
    soak_text_e2e_a=
    soak_text_e2e_b=
}

scenario_lifecycle_soak() {
    seconds=${E2E_SOAK_SECONDS:-90}
    restart_every=${E2E_SOAK_RESTART_EVERY:-1}
    max_rss_growth=${E2E_SOAK_MAX_RSS_GROWTH_KIB:-65536}
    rss_baseline=
    soak_cycle=0
    soak_events=0
    soak_replacement=R0
    soak_config
    soak_open_sinks && start_daemon || return 2
    revocation=unsupported
    command -v revoke_output >/dev/null 2>&1 && revocation=0
    deadline=$(($(date +%s) + seconds))
    while [ "$(date +%s)" -lt "$deadline" ]; do
        soak_cycle=$((soak_cycle + 1))

        activate e2e-a || { printf 'cycle %s: could not focus A' "$soak_cycle"; return 2; }
        soak_expand e2e-a expansion || return $?

        # Focus moves to another window between expansions.
        activate e2e-b || { printf 'cycle %s: could not focus B' "$soak_cycle"; return 2; }
        soak_expand e2e-b focus-change || return $?

        # A reload takes effect without a restart.
        soak_replacement=R$soak_cycle
        generation=$(status_field "$(daemon_status)" config_generation)
        soak_config
        wait_until 50 config_generation_changed_from "$generation" || {
            status=$(daemon_status 2>/dev/null || true)
            printf 'cycle %s: the daemon did not load the edited configuration (generation %s -> %s, config_state=%s, config_last_reload_failure=%s); ' \
                "$soak_cycle" "$generation" \
                "$(status_field "$status" config_generation)" \
                "$(status_field "$status" config_state)" \
                "$(status_field "$status" config_last_reload_failure)"
            describe e2e-b
            return 1
        }
        soak_expand e2e-b reload || return $?

        # The daemon is killed and started again.
        if [ "$restart_every" -gt 0 ] && [ $((soak_cycle % restart_every)) -eq 0 ]; then
            kill -9 "$daemon_pid" 2>/dev/null
            wait "$daemon_pid" 2>/dev/null
            exec 3>&-
            stdin_open=0
            daemon_pid=
            start_daemon || { printf 'cycle %s: the daemon did not restart' "$soak_cycle"; return 2; }
            soak_expand e2e-b daemon-restart || return $?
        fi

        # Output access is revoked while a trigger is in flight. Nothing may
        # be typed (the trigger never reached the window, so erasing it would
        # delete real text), and nothing stale may be replayed after the
        # route reconnects.
        if [ "$revocation" != unsupported ]; then
            reconnects=$(status_field "$(daemon_status)" output_reconnect_total)
            revoke_output || { printf 'cycle %s: could not revoke output' "$soak_cycle"; return 2; }
            daemon_sees ";s"
            sleep 0.5
            restore_output || { printf 'cycle %s: could not restore output' "$soak_cycle"; return 2; }
            # The failed attempt must have made the daemon reconnect.
            wait_until 150 output_reconnected_since "${reconnects:-0}" || {
                printf 'cycle %s: output did not reconnect after revocation; ' "$soak_cycle"
                printf 'output_connection_state=%s' \
                    "$(status_field "$(daemon_status)" output_connection_state)"
                return 1
            }
            sleep 1.5
            soak_check e2e-b "$soak_text_e2e_b" output-revocation || return 1
            # Whatever the engine buffered before the disconnect must not
            # complete a trigger now: a delimiter clears it.
            daemon_sees " "
            user_types e2e-b "$soak_text_e2e_b " " " || return 2
            soak_text_e2e_b="$soak_text_e2e_b "
            soak_expand e2e-b after-revocation || return $?
            revocation=$((revocation + 1))
        fi

        # The target windows close and new ones open.
        soak_close_sinks
        soak_open_sinks || { printf 'cycle %s: could not reopen the windows' "$soak_cycle"; return 2; }

        # One cycle has warmed up every path; later growth is measured
        # against that.
        if [ -z "$rss_baseline" ]; then
            rss_baseline=$(status_field "$(daemon_status)" memory_rss_kib)
        fi
    done
    status=$(daemon_status)
    rss=$(status_field "$status" memory_rss_kib)
    printf '%s cycles, %s verified expansions in %ss, %s output revocations; rss_kib=%s high_water_kib=%s' \
        "$soak_cycle" "$soak_events" "$seconds" "$revocation" \
        "$rss" "$(status_field "$status" memory_high_water_kib)"
    [ "$soak_cycle" -gt 0 ] || return 1
    if [ "$restart_every" -eq 0 ] && [ -n "$rss_baseline" ] && [ -n "$rss" ]; then
        growth=$((rss - rss_baseline))
        printf '; one daemon throughout, rss growth after cycle 1: %s KiB' "$growth"
        [ "$growth" -le "$max_rss_growth" ] || {
            printf ' (limit %s KiB)' "$max_rss_growth"
            return 1
        }
    fi
}

# --- clipboard and forms -----------------------------------------------

clipboard_config() {
    e2e_extra_settings='allow_clipboard = true
clipboard_mode = "fresh"'
    write_config <<'EOF'
[[expansion]]
trigger = ";q"
replacement = "{{clipboard}}"
EOF
    e2e_extra_settings=
}

# The clipboard's plain text, read over ext-data-control when the helper is
# built, like session_clipboard_types. wl-paste maps a toplevel on KWin to
# read the clipboard: polling it took keyboard focus from the window under
# test, and the poll could succeed before KWin gave focus back, so the next
# typed trigger went to wl-paste's window and the daemon was admitted to
# erase there (the intermittent browser-expansion failures).
# A compositor without ext-data-control makes the helper fail; only then is
# wl-paste used.
session_clipboard_is() {
    if [ -x "$bin/wx-e2e-secret-clip" ]; then
        clip_status=0
        clipboard_text=$("$bin/wx-e2e-secret-clip" --read 2>>"$case_dir/clipboard.log") ||
            clip_status=$?
        if [ "$clip_status" -eq 0 ]; then
            [ "$clipboard_text" = "$1" ]
            return
        fi
        # Not readable yet (wait_until retries), or no protocol at all.
        [ "$clip_status" -eq 3 ] && clipboard_fallback_allowed || return 1
    fi
    [ "$(wl-paste --type='text/plain;charset=utf-8' --no-newline 2>/dev/null)" = "$1" ]
}

scenario_clipboard_variable() {
    # The daemon reads the private session's clipboard at render time (over
    # data-control where offered, else wl-paste) and types it in place of
    # the trigger.
    command -v wl-copy >/dev/null 2>&1 || {
        printf 'wl-copy is not installed'
        return 2
    }
    clipboard_config
    start_input_method_case start_sink || return 2
    activate e2e-a || return 2
    seed_session_clipboard 'hello' || {
        printf 'the session clipboard did not report the copied text'
        return 2
    }
    activate e2e-a || return 2
    expand_in e2e-a "" ";q" || return 2
    wait_until 50 sink_text_is e2e-a "hello"
    result=$?
    if [ "$result" -ne 0 ]; then
        # Capture counters and outcome categories without collecting clipboard
        # or snippet contents. This distinguishes a clipboard read failure
        # from a trigger that never reached the matcher.
        daemon_status >"$case_dir/daemon-status-after.txt" 2>&1 || true
    fi
    describe e2e-a
    return "$result"
}

scenario_clipboard_empty_fails_closed() {
    # With nothing on the clipboard the snippet must not expand: the trigger
    # stays and nothing is erased or half-typed.
    command -v wl-copy >/dev/null 2>&1 || {
        printf 'wl-copy is not installed'
        return 2
    }
    clipboard_config
    start_input_method_case start_sink || return 2
    clear_session_clipboard
    activate e2e-a || return 2
    expand_in e2e-a "" ";q" || return 2
    sleep 1.5
    sink_text_is e2e-a ";q"
    result=$?
    describe e2e-a
    return "$result"
}

# A form helper that behaves like the real dialog towards the compositor: it
# maps its own toplevel, which takes focus from the origin window, then
# answers and closes. While form-release exists in the case directory it
# waits for that file to say "go" before closing, so a scenario can move
# focus while the form is open.
write_form_helper() {
    helper="$case_dir/form-helper"
    cat >"$helper" <<EOF
#!/bin/sh
"$bin/wx-e2e-sink" e2e-form "$case_dir/e2e-form.json" >>"$case_dir/e2e-form.log" 2>&1 &
form_pid=\$!
tries=50
while [ "\$tries" -gt 0 ]; do
    [ "\$(jq -r .focused "$case_dir/e2e-form.json" 2>/dev/null)" = true ] && break
    sleep 0.1
    tries=\$((tries - 1))
done
printf '%s\n' "\$tries" >"$case_dir/form-focus-tries"
if [ -e "$case_dir/form-release" ]; then
    tries=100
    while [ "\$tries" -gt 0 ] && [ "\$(cat "$case_dir/form-release")" != go ]; do
        sleep 0.1
        tries=\$((tries - 1))
    done
fi
kill "\$form_pid" 2>/dev/null
wait "\$form_pid" 2>/dev/null
printf '%s' '{"field:name":"Ada"}'
EOF
    chmod 700 "$helper"
    export WAYEXPAND_FORM_HELPER="$helper"
}

form_helper_took_focus() {
    [ -s "$case_dir/form-focus-tries" ] && [ "$(cat "$case_dir/form-focus-tries")" -gt 0 ]
}

form_config() {
    write_config <<'EOF'
[[expansion]]
trigger = "frm"
replacement = "Hello {{field:name|required}}"
EOF
}

scenario_form_returns_to_origin() {
    # Forms open only on routes that verify the trigger at the cursor, so
    # this runs on the input-method route. The form window takes focus; when
    # it closes the compositor returns focus to the origin toplevel, and the
    # rendered form must replace the trigger there.
    write_form_helper
    form_config
    start_input_method_case start_sink || return 2
    wait_until 50 sink_text_input_active e2e-a || return 2
    expand_in e2e-a "" "frm" || return 2
    wait_until 100 sink_text_is e2e-a "Hello Ada"
    result=$?
    if ! form_helper_took_focus; then
        printf 'form window never took focus; '
        describe e2e-a
        return 2
    fi
    describe e2e-a
    return "$result"
}

scenario_form_focus_moved_fails_closed() {
    # Focus goes to another window while the form is open. The completed
    # form must not be typed into that window, nor into the origin later.
    write_form_helper
    printf wait >"$case_dir/form-release"
    form_config
    start_sink e2e-b && start_input_method_case start_sink || return 2
    activate e2e-a || return 2
    wait_until 50 sink_text_input_active e2e-a || return 2
    expand_in e2e-a "" "frm" || return 2
    if ! wait_until 80 form_helper_took_focus; then
        printf go >"$case_dir/form-release"
        printf 'form window never took focus; '
        describe e2e-a
        return 2
    fi
    if ! activate e2e-b; then
        printf go >"$case_dir/form-release"
        printf 'could not move focus to B'
        return 2
    fi
    printf go >"$case_dir/form-release"
    sleep 2
    result=0
    sink_text_contains e2e-a "Ada" && result=1
    sink_text_contains e2e-b "Ada" && result=1
    printf 'A: %s; B: %s' "$(describe e2e-a)" "$(describe e2e-b)"
    return "$result"
}

# --- runner -------------------------------------------------------------

# run_scenarios ALL: run $E2E_SCENARIOS, or every scenario in ALL.
run_scenarios() {
    [ "$scenarios" = all ] && scenarios=$1
    for name in $scenarios; do
        printf '%s\n' "$name" >>"$results.expected"
    done
    for name in $scenarios; do
        function_name="scenario_$(printf '%s' "$name" | tr '-' '_')"
        if ! command -v "$function_name" >/dev/null 2>&1; then
            printf 'fail %s unknown scenario\n' "$name" >>"$results"
            continue
        fi
        begin_case "$name"
        # Run in this shell (not a $(...) subshell) so end_case can stop the
        # daemon and sinks the scenario started.
        if "$function_name" >"$case_dir/detail" 2>>"$case_dir/scenario.log"; then
            code=0
        else
            code=$?
        fi
        end_case
        detail=$(cat "$case_dir/detail")
        case "$code" in
            0) outcome=pass ;;
            1) outcome=fail ;;
            *) outcome=unverified ;;
        esac
        printf '%s %s %s\n' "$outcome" "$name" "$detail" >>"$results"
    done
}

# Session scripts install this as their EXIT trap, naming their cleanup
# (default end_case). It marks the run complete only on a clean exit, so a
# session that dies part-way is never read as a finished suite.
e2e_session_exit() {
    e2e_exit_status=$?
    "${1:-end_case}"
    if [ "$e2e_exit_status" -eq 0 ]; then
        : >"$results.complete"
    fi
    exit "$e2e_exit_status"
}

# Shared behavioral contract for the headless compositor runners. Keep the
# route-specific layout and clipboard scenarios alongside these profiles,
# but run the same core checks for every output and input-method backend.
run_backend_conformance_suite() {
    profile=$1
    shift
    case "$profile" in
        output)
            suite='expansion-replaces-trigger consecutive-expansions long-replacement
synthetic-output-is-not-rematched word-boundary-reinserts-delimiter
cursor-placement multiline-replacement unicode-insertion unicode-exact-or-refused
app-filter-fails-closed command-expansion-completes
focus-change-during-expansion target-closes-during-expansion
config-reload daemon-restart clipboard-variable clipboard-empty-fails-closed
keystroke-route-refuses-without-consent'
            ;;
        output-x11)
            # The shared clipboard scenarios seed the Wayland clipboard; the
            # X11 session runs its own CLIPBOARD-selection variants.
            suite='expansion-replaces-trigger consecutive-expansions long-replacement
synthetic-output-is-not-rematched word-boundary-reinserts-delimiter
cursor-placement multiline-replacement unicode-insertion unicode-exact-or-refused
app-filter-fails-closed command-expansion-completes
focus-change-during-expansion target-closes-during-expansion
config-reload daemon-restart keystroke-route-refuses-without-consent'
            ;;
        input-method)
            suite='expansion-replaces-trigger consecutive-expansions long-replacement
synthetic-output-is-not-rematched input-method-expansion
word-boundary-reinserts-delimiter cursor-placeholder-fails-closed multiline-replacement
input-method-pass-through input-method-backspace
input-method-backspace-repeat
input-method-password-field input-method-pin-field'
            ;;
        *)
            printf 'unknown backend conformance profile: %s\n' "$profile" >&2
            return 2
            ;;
    esac
    # Stdin supplies trigger text directly to the daemon, so synthetic output
    # cannot re-enter the capture path. Keep this scenario for real capture
    # profiles (input-method or evdev), but do not count an impossible check.
    if [ "$profile" != input-method ] && [ "$e2e_input_source" = stdin ]; then
        filtered_suite=
        for scenario in $suite; do
            [ "$scenario" = synthetic-output-is-not-rematched ] && continue
            if [ -n "$filtered_suite" ]; then
                filtered_suite="$filtered_suite $scenario"
            else
                filtered_suite=$scenario
            fi
        done
        suite=$filtered_suite
    fi
    run_scenarios "$suite $*"
}
