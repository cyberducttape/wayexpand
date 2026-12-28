#!/usr/bin/env python3
"""Tests for check-zbus-advisory-exception.py."""
import importlib.util
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-zbus-advisory-exception.py")
spec = importlib.util.spec_from_file_location("check", SCRIPT)
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


def lock(*versions, source=check.CRATES_IO):
    return {
        "package": [{"name": "zbus", "version": v, "source": source} for v in versions]
        + [{"name": "zbus_macros", "version": "5.0.0", "source": source}]
    }


class ZbusGate(unittest.TestCase):
    def test_reviewed_versions_pass(self):
        self.assertEqual(check.problems(lock("5.19.1", "6.9.0")), [])
        self.assertEqual(check.problems(lock("5.20.0", "6.10.2")), [])

    def test_build_metadata_does_not_change_the_version(self):
        self.assertEqual(check.problems(lock("5.19.1+build.7")), [])
        self.assertEqual(len(check.problems(lock("5.19.0+build.7"))), 1)

    def test_unpatched_versions_fail(self):
        self.assertEqual(len(check.problems(lock("5.19.0", "6.9.0"))), 1)
        self.assertEqual(len(check.problems(lock("5.19.1", "6.3.0"))), 1)

    def test_prereleases_fail(self):
        for version in ("5.19.1-rc.1", "6.9.0-alpha.1", "5.20.0-beta", "6.9.0-0"):
            with self.subTest(version=version):
                self.assertEqual(len(check.problems(lock(version))), 1)

    def test_malformed_versions_fail(self):
        for version in ("5.19.1.0", "5.19", "05.19.1", "5.19.01", "v5.19.1",
                        "5.19.1-", "5.19.1+", "5.19.1-rc..1", "not-a-version", ""):
            with self.subTest(version=version):
                self.assertEqual(len(check.problems(lock(version))), 1)

    def test_unreviewed_major_versions_fail(self):
        self.assertEqual(len(check.problems(lock("4.4.0"))), 1)
        self.assertEqual(len(check.problems(lock("7.0.0"))), 1)

    def test_non_registry_sources_fail(self):
        git = "git+https://github.com/dbus2/zbus?rev=abc#abc"
        self.assertEqual(len(check.problems(lock("5.19.1", source=git))), 1)
        self.assertEqual(len(check.problems(lock("5.19.1", source=None))), 1)

    def test_every_lockfile_is_checked(self):
        with tempfile.TemporaryDirectory() as directory:
            good = Path(directory, "good.lock")
            bad = Path(directory, "bad.lock")
            good.write_text('[[package]]\nname = "zbus"\nversion = "5.19.1"\n'
                            f'source = "{check.CRATES_IO}"\n')
            bad.write_text('[[package]]\nname = "zbus"\nversion = "5.19.0"\n'
                           f'source = "{check.CRATES_IO}"\n')
            result = subprocess.run([sys.executable, SCRIPT, str(good), str(bad)],
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 1)
            self.assertIn("bad.lock", result.stderr)

    def test_the_repository_lockfiles_pass(self):
        root = Path(__file__).resolve().parent.parent
        for name in check.DEFAULT_LOCKFILES:
            with self.subTest(lockfile=name):
                self.assertEqual(check.problems(tomllib.loads((root / name).read_text())), [])


if __name__ == "__main__":
    unittest.main()
