#!/usr/bin/env python3
"""Launch a real application and publish its focused editable text over AT-SPI.

    application_atspi_client.py firefox|text-editor APP_ID TITLE STATE_FILE

This is for physical compositor certification, not the headless smoke client.
It launches Firefox with a local data page containing a focused textarea, or
GNOME Text Editor with a fresh temporary document. No network content is
loaded. State is written atomically as the target application's text changes.
"""

import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import quote

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib  # noqa: E402


def find_editable(node, depth=0):
    if depth > 32:
        return
    try:
        states = node.get_state_set()
        if node.get_text_iface() is not None and states.contains(Atspi.StateType.EDITABLE):
            yield node, states
        for index in range(node.get_child_count()):
            child = node.get_child_at_index(index)
            if child is not None:
                yield from find_editable(child, depth + 1)
    except GLib.Error:
        return


def launch(kind, app_id, title, temporary):
    if kind == "firefox":
        executable = os.environ.get("WAYEXPAND_FIREFOX", "firefox")
        profile = Path(temporary) / "firefox-profile"
        profile.mkdir()
        page = (
            "<!doctype html><html><head><meta charset=utf-8><title>"
            + title
            + "</title></head><body><textarea autofocus "
            "aria-label='WayExpand certification text field' "
            "style='width:95vw;height:90vh'></textarea></body></html>"
        )
        uri = "data:text/html;charset=utf-8," + quote(page)
        return subprocess.Popen(
            [executable, "--no-remote", "--new-instance", "--profile", str(profile), "--new-window", uri],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
    if kind == "text-editor":
        executable = os.environ.get("WAYEXPAND_TEXT_EDITOR", "gnome-text-editor")
        document = Path(temporary) / (title + ".txt")
        document.write_text("", encoding="utf-8")
        return subprocess.Popen(
            [executable, "--standalone", "--new-window", str(document)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
    raise ValueError(f"unsupported application kind: {kind}")


def find_target(kind):
    desktop = Atspi.get_desktop(0)
    expected = "firefox" if kind == "firefox" else "text editor"
    for index in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(index)
        if app is not None and expected in (app.get_name() or "").lower():
            return app
    return None


def main():
    kind, app_id, title, state_file = sys.argv[1:5]
    temporary = tempfile.mkdtemp(prefix="wayexpand-live-app-")
    child = launch(kind, app_id, title, temporary)
    try:
        while True:
            app = find_target(kind)
            if app is not None:
                found = list(find_editable(app))
                chosen = next(
                    (item for item in found if item[1].contains(Atspi.StateType.FOCUSED)),
                    None,
                )
                if chosen is None:
                    chosen = next(
                        (item for item in found if item[1].contains(Atspi.StateType.MULTI_LINE)),
                        None,
                    )
                if chosen is not None:
                    node, states = chosen
                    text = Atspi.Text.get_text(node, 0, -1)
                    temporary_state = state_file + ".tmp"
                    with open(temporary_state, "w", encoding="utf-8") as output:
                        json.dump(
                            {
                                "app_id": app_id,
                                "focused": states.contains(Atspi.StateType.FOCUSED),
                                "text": text,
                                "cursor": Atspi.Text.get_caret_offset(node),
                            },
                            output,
                        )
                    os.replace(temporary_state, state_file)
            if child.poll() is not None and find_target(kind) is None:
                return child.returncode or 1
            time.sleep(0.1)
    finally:
        try:
            os.killpg(child.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        if child.poll() is None:
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                child.wait()
        shutil.rmtree(temporary, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
