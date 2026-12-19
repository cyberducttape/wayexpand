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
    fd = sys.stdin.fileno()
    original = termios.tcgetattr(fd)
    received = bytearray()
    try:
        tty.setraw(fd)
        with open(ready_marker, "w", encoding="ascii") as marker:
            marker.write("ready\n")
        deadline = time.monotonic() + TOTAL_SECONDS
        while True:
            now = time.monotonic()
            wait = deadline - now
            if received:
                wait = min(wait, IDLE_SECONDS)
            if wait <= 0 or not select.select([fd], [], [], wait)[0]:
                break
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
