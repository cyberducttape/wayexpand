#!/usr/bin/env python3
"""Keep the RUSTSEC-2026-0724 exception version-specific.

deny.toml and the cargo-audit step ignore RUSTSEC-2026-0724 because
advisory-db lists only zbus >= 6.9.0 as patched, while zbus 5.19.1 carries
the same fix (upstream #2264). An advisory ID cannot be ignored for one
version only, so this check fails if Cargo.lock ever resolves a zbus the
exception was not reviewed for: any 5.x below 5.19.1, any 6.x below 6.9.0,
or a major version other than 5 and 6. Remove it with the exception once
advisory-db lists 5.19.1 as patched.

Usage: check-zbus-advisory-exception.py [Cargo.lock]
"""
import sys
import tomllib
from pathlib import Path

# Lowest reviewed (patched) version per major release.
PATCHED = {5: (5, 19, 1), 6: (6, 9, 0)}


def parse(version: str) -> tuple[int, ...] | None:
    core = version.split("+", 1)[0].split("-", 1)[0]
    try:
        return tuple(int(part) for part in core.split("."))
    except ValueError:
        return None


def problems(lock: dict) -> list[str]:
    found = []
    for package in lock.get("package", []):
        if package.get("name") != "zbus":
            continue
        version = package.get("version", "")
        parsed = parse(version)
        floor = PATCHED.get(parsed[0]) if parsed else None
        if floor is None or parsed < floor:
            found.append(version)
    return found


def main() -> int:
    path = Path(sys.argv[1] if len(sys.argv) > 1 else "Cargo.lock")
    try:
        lock = tomllib.loads(path.read_text())
    except (OSError, tomllib.TOMLDecodeError) as error:
        print(f"error: cannot read {path}: {error}", file=sys.stderr)
        return 2
    bad = problems(lock)
    if bad:
        print(
            "error: Cargo.lock resolves zbus " + ", ".join(bad) + ", which the "
            "RUSTSEC-2026-0724 exception was not reviewed for (patched: "
            ">= 5.19.1 for zbus 5, >= 6.9.0 for zbus 6). Update zbus or review "
            "the advisory again before changing this check.",
            file=sys.stderr,
        )
        return 1
    if not any(p.get("name") == "zbus" for p in lock.get("package", [])):
        print("note: Cargo.lock has no zbus; the RUSTSEC-2026-0724 exception can go")
    print("zbus versions are covered by the reviewed RUSTSEC-2026-0724 exception")
    return 0


if __name__ == "__main__":
    sys.exit(main())
