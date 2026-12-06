#!/usr/bin/env python3
"""Verify WayExpand IBus replacement in a real Chromium text field.

The browser is isolated in a temporary profile and opened on a local page.
The fixed test trigger is sent by XTEST only after Mutter confirms the browser
window is focused. This exercises Chromium's input-method integration and DOM
text field, but does not certify native Wayland or physical keyboard delivery.
"""

import argparse
import json
import os
import signal
import shutil
import subprocess
import time
import urllib.error
import urllib.request
from pathlib import Path

import websocket


APP_ID = "org.wayexpand.GnomeBrowserIbus"
TITLE = f"WayExpand browser IBus acceptance {APP_ID}"
TRIGGER = ";e2e"
EXPECTED = "expanded"
TIMEOUT_SECONDS = 20
BROWSER_STARTUP_TIMEOUT_SECONDS = 45


def fail(message):
    raise SystemExit(message)


def wait_for(predicate, description, timeout=TIMEOUT_SECONDS):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.05)
    fail(f"timed out waiting for {description}")


def find_acceptance_page(targets, expected_url):
    """Ignore Chromium startup tabs and select only the isolated test page."""
    for target in targets:
        if (
            target.get("type") == "page"
            and target.get("url") == expected_url
            and target.get("webSocketDebuggerUrl")
        ):
            return target["webSocketDebuggerUrl"]
    return None


def browser_startup_diagnostics(process, profile, active_port, log_path):
    """Return bounded, content-free process state when Chromium startup stalls."""
    proc_dir = Path("/proc") / str(process.pid)
    fields = {}
    try:
        for line in (proc_dir / "status").read_text(encoding="ascii").splitlines():
            key, separator, value = line.partition(":")
            if separator and key in {"State", "Threads", "VmRSS"}:
                fields[key.lower()] = value.strip().replace("\t", " ")
    except OSError:
        pass
    try:
        fields["wait_channel"] = (proc_dir / "wchan").read_text(encoding="ascii").strip()
    except OSError:
        fields["wait_channel"] = "unavailable"
    try:
        fields["child_count"] = len(
            (proc_dir / "task" / str(process.pid) / "children").read_text().split()
        )
    except OSError:
        fields["child_count"] = "unavailable"
    try:
        profile_entries = sorted(path.name for path in profile.iterdir())[:12]
    except OSError:
        profile_entries = []
    try:
        log_bytes = Path(log_path).stat().st_size
    except OSError:
        log_bytes = "unavailable"
    return (
        f"browser_pid={process.pid}, exit_code={process.poll()}, "
        f"proc_state={fields.get('state', 'unavailable')}, "
        f"threads={fields.get('threads', 'unavailable')}, "
        f"rss={fields.get('vmrss', 'unavailable')}, "
        f"wait_channel={fields['wait_channel']}, "
        f"child_count={fields['child_count']}, "
        f"devtools_port_file={active_port.is_file()}, "
        f"browser_log_bytes={log_bytes}, "
        f"profile_entries={','.join(profile_entries) or 'none'}"
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--browser", required=True)
    parser.add_argument("--profile", required=True)
    parser.add_argument("--page", required=True)
    parser.add_argument("--ready-marker", required=True)
    parser.add_argument("--focus-marker", required=True)
    parser.add_argument("--armed-marker", required=True)
    parser.add_argument("--status-file", required=True)
    parser.add_argument("--log", required=True)
    args = parser.parse_args()

    for name in ("DISPLAY", "XAUTHORITY", "IBUS_ADDRESS"):
        if not os.environ.get(name):
            fail(f"{name} must identify GNOME's private XWayland/IBus session")
    if os.environ.get("GTK_IM_MODULE") != "ibus":
        fail("GTK_IM_MODULE must be set to ibus for the browser process")

    page = Path(args.page)
    page.write_text(
        "<!doctype html><meta charset=utf-8>"
        f"<title>{TITLE}</title>"
        "<label>WayExpand IBus acceptance "
        "<textarea id=target autofocus></textarea></label>"
        "<script>window.wxKeydowns=0;"
        "addEventListener('keydown',()=>window.wxKeydowns++,true)</script>",
        encoding="utf-8",
    )
    profile = Path(args.profile)
    profile.mkdir(mode=0o700, parents=True, exist_ok=True)
    status_file = Path(args.status_file)

    def status_snapshot():
        try:
            return json.loads(status_file.read_text(encoding="utf-8"))
        except (OSError, ValueError, TypeError):
            return {}

    # Take this before Chromium creates its input context. A snapshot taken
    # after window activation can miss the FocusIn transition if the browser
    # already reported focus while Mutter was mapping its XWayland window.
    initial_status = status_snapshot()
    initial_focus_ins = int(initial_status.get("totals", {}).get("focus_ins", 0))
    log_file = open(args.log, "wb")
    print(
        "Starting Chromium acceptance client "
        f"(executable={args.browser}, pid pending, profile={profile})",
        flush=True,
    )
    process = subprocess.Popen(
        [
            args.browser,
            f"--user-data-dir={profile}",
            # Unprivileged containers cannot start Chromium's sandbox. Only
            # the disposable CI container sets this, for a local test page.
            *(["--no-sandbox"] if os.environ.get("E2E_BROWSER_NO_SANDBOX") == "1" else []),
            "--no-first-run",
            # Keep the isolated acceptance browser from opening a system
            # keyring prompt that can steal focus from the test field.
            "--password-store=basic",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--disable-dev-shm-usage",
            "--ozone-platform=x11",
            "--remote-debugging-port=0",
            "--remote-allow-origins=*",
            page.as_uri(),
        ],
        stdout=log_file,
        stderr=subprocess.STDOUT,
        env=os.environ.copy(),
        start_new_session=True,
    )
    print(f"Chromium process started (pid={process.pid})", flush=True)

    def terminate(signum, _frame):
        raise SystemExit(f"received signal {signum}")

    signal.signal(signal.SIGTERM, terminate)
    signal.signal(signal.SIGINT, terminate)
    connection = None
    try:
        active_port = profile / "DevToolsActivePort"
        last_startup_state = {"description": "DevToolsActivePort has not been observed"}

        expected_page_url = page.resolve().as_uri()

        def devtools_url():
            if process.poll() is not None:
                fail(f"browser exited during startup ({process.returncode}); see {args.log}")
            if not active_port.is_file():
                last_startup_state["description"] = "DevToolsActivePort is absent"
                return None
            try:
                lines = active_port.read_text(encoding="utf-8").splitlines()
            except OSError as error:
                last_startup_state["description"] = (
                    f"DevToolsActivePort could not be read ({type(error).__name__})"
                )
                return None
            if len(lines) < 2:
                last_startup_state["description"] = (
                    f"DevToolsActivePort is incomplete ({len(lines)} lines)"
                )
                return None
            try:
                port = int(lines[0])
            except ValueError:
                last_startup_state["description"] = "DevToolsActivePort has an invalid port"
                return None
            try:
                with urllib.request.urlopen(
                    f"http://127.0.0.1:{port}/json/list", timeout=1
                ) as response:
                    targets = json.load(response)
            except (OSError, urllib.error.URLError, json.JSONDecodeError) as error:
                last_startup_state["description"] = (
                    "DevToolsActivePort exists but its endpoint is not ready "
                    f"({type(error).__name__})"
                )
                return None
            target = find_acceptance_page(targets, expected_page_url)
            last_startup_state["description"] = (
                "DevTools endpoint is responsive but the isolated page is not listed"
                if target is None
                else "isolated page is ready"
            )
            return target

        try:
            ws_url = wait_for(
                devtools_url,
                "Chromium's isolated acceptance page",
                timeout=BROWSER_STARTUP_TIMEOUT_SECONDS,
            )
        except SystemExit as error:
            log_file.flush()
            try:
                browser_log_tail = Path(args.log).read_text(
                    encoding="utf-8", errors="replace"
                ).splitlines()[-20:]
            except OSError:
                browser_log_tail = []
            fail(
                f"{error}; pid={process.pid}, "
                f"exit_status={process.poll()}, "
                f"active_port_present={active_port.exists()}, "
                f"startup_state={last_startup_state['description']}; "
                f"{browser_startup_diagnostics(process, profile, active_port, args.log)}; "
                f"Chromium log tail={browser_log_tail!r}"
            )
        connection = websocket.create_connection(ws_url, timeout=2)
        next_id = 0

        def evaluate(expression):
            nonlocal next_id
            next_id += 1
            request_id = next_id
            connection.send(
                json.dumps(
                    {
                        "id": request_id,
                        "method": "Runtime.evaluate",
                        "params": {"expression": expression, "returnByValue": True},
                    }
                )
            )
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                response = json.loads(connection.recv())
                if response.get("id") != request_id:
                    continue
                if "error" in response:
                    fail(f"browser DOM inspection failed: {response['error']}")
                result = response.get("result", {}).get("result", {})
                return result.get("value")
            fail("timed out waiting for browser DOM inspection")

        wait_for(lambda: evaluate("document.readyState") == "complete", "browser page load")
        # readyState can already be "complete" for the target's initial blank
        # document while the acceptance page is still loading, so a single
        # title check failed intermittently. Wait for the expected title; a
        # window whose title never matches is still never activated.
        observed_title = {"value": None}

        def acceptance_title_loaded():
            observed_title["value"] = evaluate("document.title")
            return observed_title["value"] == TITLE

        try:
            try:
                wait_for(acceptance_title_loaded, "the acceptance page title", timeout=10)
            except SystemExit:
                # Chromium can lose the first navigation when its network
                # service crashes during startup (seen in headless CI), which
                # leaves a blank document in the acceptance tab. Reload that
                # same tab once; the title check below still gates activation.
                print(
                    f"acceptance page title was {observed_title['value']!r}; reloading once",
                    flush=True,
                )
                evaluate("setTimeout(() => location.reload(), 0); true")
                wait_for(acceptance_title_loaded, "the acceptance page title")
        except SystemExit:
            fail(
                "unexpected browser title "
                f"{observed_title['value']!r}; refusing to activate an unrelated window"
            )
        evaluate("document.querySelector('#target').focus()")
        Path(args.ready_marker).touch(mode=0o600)
        wait_for(lambda: Path(args.focus_marker).exists(), "Mutter-confirmed browser focus")

        def browser_context_focused():
            status = status_snapshot()
            fields = status.get("recent_fields", [])
            latest_field = fields[-1] if fields else {}
            focus_ins = int(status.get("totals", {}).get("focus_ins", 0))
            return focus_ins > initial_focus_ins and latest_field.get("focused") is True

        try:
            wait_for(
                browser_context_focused,
                "a new focused Chromium IBus context",
            )
        except SystemExit as error:
            status = status_snapshot()
            totals = status.get("totals", {})
            fields = status.get("recent_fields", [])
            latest_field = fields[-1] if fields else {}
            fail(
                f"{error}; "
                f"focus_ins_delta={int(totals.get('focus_ins', 0)) - initial_focus_ins}, "
                f"keys={totals.get('keys', 0)}, "
                f"latest_field_focused={latest_field.get('focused')}, "
                f"latest_field_surrounding={latest_field.get('surrounding_capability')}"
            )
        baseline = status_snapshot()
        baseline_keys = int(baseline.get("totals", {}).get("keys", 0))
        baseline_uncaptured = int(
            (baseline.get("recent_fields", [])[-1] if baseline.get("recent_fields") else {})
            .get("keys_without_capture", 0)
        )
        Path(args.armed_marker).touch(mode=0o600)

        deadline = time.monotonic() + TIMEOUT_SECONDS
        actual = ""
        while time.monotonic() < deadline:
            actual = evaluate("document.querySelector('#target').value") or ""
            if actual == EXPECTED:
                print("pass Chromium IBus input context replaced the test trigger in a textarea")
                return
            if actual == TRIGGER:
                status = status_snapshot()
                totals = status.get("totals", {})
                fields = status.get("recent_fields", [])
                latest_field = fields[-1] if fields else {}
                uncaptured = int(latest_field.get("keys_without_capture", 0))
                if (
                    int(totals.get("keys", 0)) > baseline_keys
                    and latest_field.get("surrounding_capability") is False
                    and uncaptured - baseline_uncaptured >= len(TRIGGER)
                ):
                    print(
                        "pass Chromium input reached WayExpand; without IBus "
                        "surrounding-text support, all trigger keys passed through unchanged"
                    )
                    return
            time.sleep(0.05)
        final_status = status_snapshot()
        final_totals = final_status.get("totals", {})
        final_fields = final_status.get("recent_fields", [])
        latest_field = final_fields[-1] if final_fields else {}
        final_uncaptured = int(latest_field.get("keys_without_capture", 0))
        value_state = (
            "replacement"
            if actual == EXPECTED
            else "trigger"
            if actual == TRIGGER
            else "empty"
            if not actual
            else "other"
        )
        fail(
            "Chromium did not insert the expected text or pass the trigger "
            "through unchanged without surrounding-text support; "
            f"value_state={value_state}, "
            f"page_keydowns={evaluate('window.wxKeydowns')}, "
            f"page_has_focus={evaluate('document.hasFocus()')}, "
            "test_value_codepoints="
            f"{','.join(f'U+{ord(character):04X}' for character in actual) or 'empty'}, "
            f"focus_ins_delta={int(final_totals.get('focus_ins', 0)) - initial_focus_ins}, "
            f"keys_delta={int(final_totals.get('keys', 0)) - baseline_keys}, "
            f"latest_field_focused={latest_field.get('focused')}, "
            f"latest_field_keys={latest_field.get('keys', 0)}, "
            f"latest_field_surrounding={latest_field.get('surrounding_capability')}, "
            "uncaptured_keys_delta="
            f"{final_uncaptured - baseline_uncaptured}"
        )
    finally:
        if connection is not None:
            try:
                connection.close()
            except Exception:
                pass
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait(timeout=5)
        log_file.close()
        shutil.rmtree(profile, ignore_errors=True)


if __name__ == "__main__":
    main()
