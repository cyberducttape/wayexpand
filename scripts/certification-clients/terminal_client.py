#!/usr/bin/env python3
"""Run the physical-input recorder inside a real Foot Wayland window.

    terminal_client.py TARGET_APP TITLE STATE_FILE

Foot is launched with its normal `foot` app ID and runs tty_client.py as the
foreground program. The live driver separately checks the daemon's current
focused app ID before accepting keyboard input as a test result.
"""

import os
import signal
import subprocess
import sys
from pathlib import Path


def stop_group(process, sig):
    try:
        os.killpg(process.pid, sig)
    except ProcessLookupError:
        pass


def main():
    target_app, title, state_file = sys.argv[1:4]
    foot = os.environ.get("WAYEXPAND_FOOT", "foot")
    recorder = Path(__file__).with_name("tty_client.py")
    python = sys.executable
    child = subprocess.Popen(
        [foot, "--app-id=foot", "--title", title, python, str(recorder), target_app, state_file],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    def terminate(_signum, _frame):
        raise KeyboardInterrupt

    signal.signal(signal.SIGTERM, terminate)
    try:
        return child.wait()
    except KeyboardInterrupt:
        return 128 + signal.SIGTERM
    finally:
        stop_group(child, signal.SIGTERM)
        try:
            child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            stop_group(child, signal.SIGKILL)
            child.wait()


if __name__ == "__main__":
    sys.exit(main())
