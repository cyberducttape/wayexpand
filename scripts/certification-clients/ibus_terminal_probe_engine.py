#!/usr/bin/env python3
"""Stand-in IBus engine for the GNOME VTE terminal-replacement probe.

Test-only. It answers one question before WayExpand's engine relies on it:
when an engine in a terminal (no surrounding text) deletes a trigger with
forwarded BackSpace keys and then inserts the replacement, does the terminal
receive both, in that order?

It recognises only the fixed test trigger. Two engines differ only in how they
insert the replacement:

- ``wxprobe-commit``: forwarded BackSpaces, then ``CommitText``;
- ``wxprobe-keys``: forwarded BackSpaces, then forwarded key presses.

It logs nothing about keys. It records only what IBus tells it about each
input context (capability bits and content type), to the file named by
``WX_TERMINAL_PROBE_LOG`` when that is set.
"""

import os
import sys

import gi

gi.require_version("IBus", "1.0")
from gi.repository import GLib, GObject, IBus  # noqa: E402

TRIGGER = ";e2e"
REPLACEMENT = "expanded"
BUS_NAME = "org.wayexpand.TerminalProbe"
# evdev key codes (IBus passes evdev codes; front ends add 8 for X11).
KEY_BACKSPACE = 14
LETTER_KEYCODES = {
    "a": 30, "d": 32, "e": 18, "n": 49, "p": 25, "x": 45,
}


def forward_key(engine, keyval, keycode):
    engine.forward_key_event(keyval, keycode, 0)
    engine.forward_key_event(keyval, keycode, IBus.ModifierType.RELEASE_MASK)


class ProbeEngine(IBus.Engine):
    commit_replacement = True

    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        self.recent = ""
        self.capabilities = None
        self.content_type = None

    def note(self, event):
        path = os.environ.get("WX_TERMINAL_PROBE_LOG")
        if not path:
            return
        with open(path, "a", encoding="ascii") as log:
            log.write(
                f"{event} capabilities={self.capabilities} "
                f"content_type={self.content_type}\n"
            )

    def do_set_capabilities(self, capabilities):
        self.capabilities = capabilities

    def do_set_content_type(self, purpose, hints):
        self.content_type = (purpose, hints)

    def do_focus_in(self):
        self.recent = ""
        self.note("focus-in")

    def do_reset(self):
        self.recent = ""

    def do_process_key_event(self, keyval, keycode, state):
        if state & IBus.ModifierType.RELEASE_MASK:
            return False
        if not 0x20 <= keyval <= 0x7E or state & (
            IBus.ModifierType.CONTROL_MASK | IBus.ModifierType.MOD1_MASK
        ):
            self.recent = ""
            return False
        self.recent = (self.recent + chr(keyval))[-len(TRIGGER):]
        if self.recent != TRIGGER:
            return False
        self.recent = ""
        self.note("trigger")
        # The final trigger key is consumed; the rest already reached the
        # terminal and is deleted.
        for _ in range(len(TRIGGER) - 1):
            forward_key(self, IBus.KEY_BackSpace, KEY_BACKSPACE)
        if self.commit_replacement:
            self.commit_text(IBus.Text.new_from_string(REPLACEMENT))
        else:
            for character in REPLACEMENT:
                forward_key(self, ord(character), LETTER_KEYCODES[character])
        return True


class CommitProbeEngine(ProbeEngine):
    __gtype_name__ = "WxTerminalProbeCommit"
    commit_replacement = True


class KeysProbeEngine(ProbeEngine):
    __gtype_name__ = "WxTerminalProbeKeys"
    commit_replacement = False


def main():
    if "--ibus" not in sys.argv[1:]:
        print("start this engine through IBus (--ibus)", file=sys.stderr)
        return 2
    IBus.init()
    bus = IBus.Bus()
    if not bus.is_connected():
        print("IBus is not running", file=sys.stderr)
        return 1
    loop = GLib.MainLoop()
    bus.connect("disconnected", lambda _bus: loop.quit())
    factory = IBus.Factory.new(bus.get_connection())
    factory.add_engine("wxprobe-commit", GObject.type_from_name("WxTerminalProbeCommit"))
    factory.add_engine("wxprobe-keys", GObject.type_from_name("WxTerminalProbeKeys"))
    bus.request_name(BUS_NAME, 0)
    loop.run()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
