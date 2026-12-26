#!/usr/bin/env python3
"""Probe whether an IBus engine can replace a trigger in a VTE terminal.

VTE reports no surrounding text, so an engine can only delete a trigger by
forwarding BackSpace keys. This fixture opens a GTK 4 VTE terminal in the
private GNOME session, records the raw bytes the terminal delivers to its
child, and classifies them. It is a measurement, not a pass/fail check: the
harness reports the verdict. Only fixed test text is typed.
"""

import argparse
import os
import sys

import gi

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from gtk_ibus_e2e import update_focus_stability, update_readiness_marker  # noqa: E402

TIMEOUT_US = 25_000_000
ORDERED = b";e2" + b"\x7f" * 3 + b"expanded"


def classify(received):
    applied = []
    for byte in received:
        if byte in (0x7F, 0x08):
            if applied:
                applied.pop()
        else:
            applied.append(byte)
    final = bytes(applied)
    if received == ORDERED:
        return "ordered"
    if final == b"expanded":
        return "applied-other-sequence"
    if sorted(received) == sorted(ORDERED):
        return "reordered"
    if received == b";e2e":
        return "not-replaced"
    return "lost-or-changed"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", required=True)
    parser.add_argument("--child-ready", required=True)
    args = parser.parse_args()
    gi.require_version("Gtk", "4.0")
    gi.require_version("Vte", "3.91")
    from gi.repository import Gio, GLib, Gtk, Vte

    focus_marker = os.environ["GTK_E2E_FOCUS_MARKER"]
    ready_marker = os.environ["GTK_E2E_READY_MARKER"]
    application_id = os.environ["GTK_E2E_APP_ID"]
    update_readiness_marker(ready_marker, False)
    Gtk.init()
    application = Gtk.Application(
        application_id=application_id, flags=Gio.ApplicationFlags.NON_UNIQUE
    )
    application.register(None)
    window = Gtk.ApplicationWindow(application=application)
    window.set_title(f"WayExpand VTE probe {application_id}")
    window.set_default_size(1280, 800)
    terminal = Vte.Terminal()
    terminal.set_hexpand(True)
    terminal.set_vexpand(True)
    window.set_child(terminal)
    window.fullscreen()
    window.present()
    terminal.grab_focus()

    child = os.path.join(os.path.dirname(os.path.abspath(__file__)), "vte_probe_child.py")
    state = {"exited": None, "focused_since": None, "failed": None}
    loop = GLib.MainLoop()
    started_at = GLib.get_monotonic_time()
    # A case typed in parts allows its child more time; keep a margin over it.
    timeout_us = max(
        TIMEOUT_US,
        int((float(os.environ.get("WX_VTE_TIMEOUT_SECONDS", 0)) + 5) * 1_000_000),
    )

    def spawned(_terminal, pid, error, *_data):
        if error is not None or pid < 0:
            state["failed"] = f"VTE could not start the probe child: {error}"
            loop.quit()

    terminal.spawn_async(
        Vte.PtyFlags.DEFAULT, None,
        [sys.executable, "-I", child, args.output, args.child_ready],
        None, GLib.SpawnFlags.DEFAULT, None, None, -1, None, spawned, None,
    )

    def child_exited(_terminal, status):
        state["exited"] = status
        loop.quit()

    terminal.connect("child-exited", child_exited)

    def tick():
        now = GLib.get_monotonic_time()
        if now - started_at > timeout_us:
            state["failed"] = "the probe child did not finish"
            loop.quit()
            return False
        if not os.path.exists(focus_marker):
            return True
        child_ready = os.path.exists(args.child_ready)
        state["focused_since"], stable = update_focus_stability(
            child_ready, window.is_active(), terminal.has_focus(),
            state["focused_since"], now,
        )
        update_readiness_marker(ready_marker, stable)
        if not (window.is_active() and terminal.has_focus()):
            window.present()
            window.set_focus(terminal)
        return True

    GLib.timeout_add(20, tick)
    loop.run()
    window.close()
    settings = Gtk.Settings.get_default()
    im_setting = settings.get_property("gtk-im-module") if settings else None
    context = (
        f"GTK_IM_MODULE={os.environ.get('GTK_IM_MODULE')!r} "
        f"gtk-im-module={im_setting!r} vte={Vte.get_major_version()}."
        f"{Vte.get_minor_version()}.{Vte.get_micro_version()}"
    )
    if state["failed"]:
        print(f"probe-error {state['failed']} {context}")
        return 1
    try:
        with open(args.output, "rb") as result:
            received = result.read()
    except OSError as error:
        print(f"probe-error no result: {error} {context}")
        return 1
    # The bytes are fixed test text and BackSpace codes, never user input.
    print(f"probe-result {classify(received)} bytes={received!r} {context}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
