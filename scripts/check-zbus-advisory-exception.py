#!/usr/bin/env python3
"""Keep the RUSTSEC-2026-0724 exception version-specific.

deny.toml and the cargo-audit step ignore RUSTSEC-2026-0724 because
advisory-db lists only zbus >= 6.9.0 as patched, while zbus 5.19.1 carries
the same fix (upstream #2264). An advisory ID cannot be ignored for one
version only, so this check fails if any checked lockfile resolves a zbus
the exception was not reviewed for:

* a version that is not strict semver MAJOR.MINOR.PATCH (with optional
  build metadata, which does not change the version),
* any prerelease (5.19.1-rc.1 is not the reviewed 5.19.1),
* zbus 5 below 5.19.1, zbus 6 below 6.9.0, or any other major version,
* a source other than the crates.io registry (a git or path zbus is not
  the reviewed release).

Remove it with the exception once advisory-db lists 5.19.1 as patched.

Usage: check-zbus-advisory-exception.py [LOCKFILE...]
       (default: Cargo.lock fuzz/Cargo.lock)
"""
import re
import sys
import tomllib
from pathlib import Path

# Lowest reviewed (patched) version per major release.
PATCHED = {5: (5, 19, 1), 6: (6, 9, 0)}
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
NUMBER = r"(0|[1-9][0-9]*)"
IDENTIFIER = r"[0-9A-Za-z-]+"
SEMVER = re.compile(
    rf"^{NUMBER}\.{NUMBER}\.{NUMBER}"
    rf"(?:-(?P<pre>{IDENTIFIER}(?:\.{IDENTIFIER})*))?"
    rf"(?:\+(?P<build>{IDENTIFIER}(?:\.{IDENTIFIER})*))?$"
)
DEFAULT_LOCKFILES = ("Cargo.lock", "fuzz/Cargo.lock")


def parse(version: str) -> tuple[int, int, int] | None:
    """A stable release's (major, minor, patch); None for a prerelease or
    anything that is not strict semver."""
    match = SEMVER.match(version)
    if not match or match.group("pre") is not None:
        return None
    return tuple(int(match.group(index)) for index in (1, 2, 3))


def problem(package: dict) -> str | None:
    version = package.get("version", "")
    source = package.get("source")
    parsed = parse(version)
    if parsed is None:
        return f"{version} (not a stable MAJOR.MINOR.PATCH release)"
    floor = PATCHED.get(parsed[0])
    if floor is None or parsed < floor:
        return f"{version} (below the reviewed patched release)"
    if source != CRATES_IO:
        return f"{version} from {source or 'a path'} (not the crates.io release)"
    return None


def problems(lock: dict) -> list[str]:
    return [
        found
        for package in lock.get("package", [])
        if package.get("name") == "zbus" and (found := problem(package))
    ]


def main() -> int:
    paths = [Path(arg) for arg in sys.argv[1:]] or [Path(p) for p in DEFAULT_LOCKFILES]
    failed = False
    for path in paths:
        try:
            lock = tomllib.loads(path.read_text())
        except (OSError, tomllib.TOMLDecodeError) as error:
            print(f"error: cannot read {path}: {error}", file=sys.stderr)
            return 2
        bad = problems(lock)
        if bad:
            failed = True
            print(
                f"error: {path} resolves zbus " + "; ".join(bad) + ", which the "
                "RUSTSEC-2026-0724 exception was not reviewed for (reviewed: "
                "crates.io zbus >= 5.19.1 in 5.x, >= 6.9.0 in 6.x, no "
                "prereleases). Update zbus or review the advisory again.",
                file=sys.stderr,
            )
        else:
            print(f"{path}: zbus versions are covered by the reviewed exception")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
