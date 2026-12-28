#!/usr/bin/env python3
"""Classify changed paths for the optional, expensive PR integration jobs."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import PurePosixPath
from typing import Iterable


OUTPUT_NAMES = ("integration", "kwin", "sway", "ibus", "gnome_extension", "x11", "concurrency")

# Code whose correctness depends on thread and process interleavings: the
# daemon's clipboard, recovery, output transactions and control socket, the
# engine's transactions, capture/output ownership in the backends, the CLI's
# and GUI's setup tasks and rollback, the action broker and its protocol, and
# child-process supervision. Every package in ci.yml's rust-concurrency
# matrix has its directory here (scripts/test-ci-change-scope.py checks it),
# so a PR touching only that package still runs its stress tests. The GNOME
# window backend is included because the CLI's setup and rollback drive its
# timed input-source activation. A PR touching any of it gets the concurrent
# stress, seeded fault and soak jobs.
#
# gnome-extension/ is deliberately absent: none of these jobs runs its
# JavaScript. The gnome_extension output runs the GNOME Shell end-to-end job,
# which exercises the extension's switch counter and activation fencing.
CONCURRENCY_ROOTS = (
    "crates/daemon",
    "crates/core",
    "crates/backend-ibus",
    "crates/backend-evdev",
    "crates/backend-input-method",
    "crates/backend-libei",
    "crates/backend-wlroots",
    "crates/backend-selection",
    "crates/session",
    "crates/backend-gnome-window",
    # Window trackers and X11 run on their own threads and reach the
    # daemon's focus handling through backend-selection (WE-1211-51).
    "crates/backend-kwin-window",
    "crates/backend-ipc-window",
    "crates/backend-cosmic-window",
    "crates/backend-toplevel-window",
    "crates/backend-x11",
    "crates/cli",
    "crates/gui",
    "crates/ui",
    "crates/action-broker",
    "crates/broker-client",
    "crates/broker-protocol",
    "crates/process-supervisor",
)
CONCURRENCY_SCRIPTS = (
    "scripts/test-concurrency-faults.sh",
    "scripts/soak-daemon.sh",
    "scripts/test-soak-failure-evidence.sh",
    "scripts/test-soak-restarts.sh",
    "scripts/test-soak-isolation.sh",
)


def under(path: str, *roots: str) -> bool:
    candidate = PurePosixPath(path)
    return any(candidate == PurePosixPath(root) or PurePosixPath(root) in candidate.parents for root in roots)


def is_workflow_or_classifier(path: str) -> bool:
    return under(path, ".github/workflows") or path == "scripts/classify-ci-changes.py"


def classify(paths: Iterable[str], full: bool = False) -> dict[str, bool]:
    changed = tuple(paths)
    if full or any(is_workflow_or_classifier(path) for path in changed):
        return {name: True for name in OUTPUT_NAMES}

    shared_desktop = ("crates/core", "crates/daemon", "crates/backend-selection", "crates/session")
    # A workspace dependency or toolchain change can affect every desktop,
    # so it runs every desktop lane (WE-1211-52, WX-1227-07). Shared Cargo
    # build configuration counts too, should it ever be committed.
    root_dependencies = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml"}
    integration = any(
        under(
            path,
            "assets",
            "crates",
            "debian",
            "desktop",
            "examples",
            "gnome-extension",
            "launchpad",
            "packs",
            "polkit",
            "scripts",
            "systemd",
            "tests",
            "udev",
        )
        or path in root_dependencies
        or path in {"PKGBUILD", "wayexpand.spec"}
        for path in changed
    )

    # Scenarios and harness helpers shared by every compositor suite.
    shared_e2e = {"scripts/e2e-lib.sh", "scripts/e2e-required-scenarios.txt"}
    kwin = any(
        under(path, *shared_desktop, "crates/backend-evdev", "crates/backend-libei", "crates/backend-kwin-window")
        or under(path, "tests/certification")
        or under(path, "crates/e2e")
        or path in shared_e2e
        or path.startswith("scripts/test-kwin")
        or path.startswith("scripts/kwin-e2e")
        or path in root_dependencies
        for path in changed
    )
    sway = any(
        under(
            path,
            *shared_desktop,
            "crates/backend-evdev",
            "crates/backend-input-method",
            "crates/backend-ipc-window",
            "crates/backend-wlroots",
        )
        or under(path, "tests/certification")
        or under(path, "crates/e2e")
        or path in shared_e2e
        or path.startswith("scripts/test-sway")
        or path.startswith("scripts/sway-e2e")
        or path in root_dependencies
        for path in changed
    )
    ibus = any(
        under(path, *shared_desktop, "crates/backend-ibus", "crates/backend-gnome-window", "crates/backend-ipc-window", "crates/backend-cosmic-window", "crates/backend-toplevel-window", "crates/backend-x11", "crates/cli", "crates/gui", "gnome-extension")
        or under(path, "tests/certification")
        or path == "desktop/wayexpand-ibus.xml"
        or path.startswith("scripts/test-ibus")
        or path.startswith("scripts/test-gnome")
        or path in root_dependencies
        for path in changed
    )
    gnome_extension = any(
        under(path, "gnome-extension", "crates/backend-gnome-window", "crates/cli", "crates/gui")
        or path.startswith("scripts/test-gnome")
        or path in root_dependencies
        for path in changed
    )
    x11 = any(
        under(path, *shared_desktop, "crates/backend-x11", "crates/e2e")
        or path in shared_e2e
        or path in {"scripts/test-x11-e2e.sh", "scripts/x11-e2e-session.sh"}
        or path in root_dependencies
        for path in changed
    )
    concurrency = any(
        under(path, *CONCURRENCY_ROOTS) or path in CONCURRENCY_SCRIPTS or path in root_dependencies
        for path in changed
    )
    return {
        "integration": integration,
        "kwin": kwin,
        "sway": sway,
        "ibus": ibus,
        "gnome_extension": gnome_extension,
        "x11": x11,
        "concurrency": concurrency,
    }


def main() -> int:
    if len(sys.argv) != 2 or not sys.argv[1]:
        print("usage: classify-ci-changes.py BASE_SHA", file=sys.stderr)
        return 2
    base = sys.argv[1]
    try:
        result = subprocess.run(
            ["git", "diff", "--name-only", "-z", f"{base}...HEAD"],
            check=True,
            stdout=subprocess.PIPE,
        )
    except subprocess.CalledProcessError as error:
        print(f"could not compare PR changes with base {base}: {error}", file=sys.stderr)
        return 1
    paths = [part.decode("utf-8", errors="surrogateescape") for part in result.stdout.split(b"\0") if part]
    decisions = classify(paths, full=os.environ.get("WAYEXPAND_EVENT_NAME") != "pull_request")
    output_path = os.environ.get("GITHUB_OUTPUT")
    if not output_path:
        print("GITHUB_OUTPUT is not set", file=sys.stderr)
        return 1
    with open(output_path, "a", encoding="utf-8") as output:
        for name, enabled in decisions.items():
            print(f"{name}={'true' if enabled else 'false'}", file=output)
    print("CI integration scope:")
    for name, enabled in decisions.items():
        print(f"  {name}: {'run' if enabled else 'skip'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
