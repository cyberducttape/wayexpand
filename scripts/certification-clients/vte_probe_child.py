#!/usr/bin/env python3
"""Record the raw bytes a terminal delivers, for the VTE probe.

Runs inside the probe's VTE terminal in raw mode, so BackSpace arrives as a
byte instead of being applied by the line discipline, and nothing is
executed. Only the fixed probe text is typed into it.
"""

import os
import select
import sys
import termios
import time
import tty

IDLE_SECONDS = 1.5
TOTAL_SECONDS = 18.0


def main():
    output, ready_marker = sys.argv[1], sys.argv[2]
    # A case typed in parts (an IBus restart in between) names a marker the
    # test creates once everything is typed; until then, idleness after the
    # first bytes does not end the recording.
    typed_marker = os.environ.get("WX_VTE_TYPED_MARKER")
    total_seconds = float(os.environ.get("WX_VTE_TIMEOUT_SECONDS", TOTAL_SECONDS))
    fd = sys.stdin.fileno()
    original = termios.tcgetattr(fd)
    received = bytearray()
    try:
        tty.setraw(fd)
        with open(ready_marker, "w", encoding="ascii") as marker:
            marker.write("ready\n")
        deadline = time.monotonic() + total_seconds
        while True:
            now = time.monotonic()
            wait = deadline - now
            typed = typed_marker is None or os.path.exists(typed_marker)
            if received or not typed:
                wait = min(wait, IDLE_SECONDS)
            if wait <= 0:
                break
            if not select.select([fd], [], [], wait)[0]:
                if received and typed:
                    break
                continue
            chunk = os.read(fd, 256)
            if not chunk:
                break
            received.extend(chunk)
    finally:
        termios.tcsetattr(fd, termios.TCSADRAIN, original)
    with open(output, "wb") as result:
        result.write(bytes(received))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
