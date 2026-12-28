#!/usr/bin/env python3
"""Tests for check-zbus-advisory-exception.py."""
import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "check", Path(__file__).with_name("check-zbus-advisory-exception.py")
)
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


def lock(*versions):
    return {"package": [{"name": "zbus", "version": v} for v in versions]
            + [{"name": "zbus_macros", "version": "5.0.0"}]}


class ZbusGate(unittest.TestCase):
    def test_reviewed_versions_pass(self):
        self.assertEqual(check.problems(lock("5.19.1", "6.9.0")), [])
        self.assertEqual(check.problems(lock("5.20.0", "6.10.2")), [])

    def test_unpatched_versions_fail(self):
        self.assertEqual(check.problems(lock("5.19.0", "6.9.0")), ["5.19.0"])
        self.assertEqual(check.problems(lock("5.19.1", "6.3.0")), ["6.3.0"])

    def test_unreviewed_major_versions_fail(self):
        self.assertEqual(check.problems(lock("4.4.0")), ["4.4.0"])
        self.assertEqual(check.problems(lock("7.0.0")), ["7.0.0"])

    def test_unparseable_versions_fail(self):
        self.assertEqual(check.problems(lock("not-a-version")), ["not-a-version"])

    def test_the_repository_lockfile_passes(self):
        root = Path(__file__).resolve().parent.parent
        import tomllib
        self.assertEqual(check.problems(tomllib.loads((root / "Cargo.lock").read_text())), [])


if __name__ == "__main__":
    unittest.main()
