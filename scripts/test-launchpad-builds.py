#!/usr/bin/env python3

import bz2
import gzip
import importlib.util
import io
import lzma
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from unittest import mock


MODULE_PATH = Path(__file__).with_name("check-launchpad-builds.py")
SPEC = importlib.util.spec_from_file_location("check_launchpad_builds", MODULE_PATH)
checker = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(checker)

PPA_PATH = Path(__file__).with_name("check-ppa-revision.py")
PPA_SPEC = importlib.util.spec_from_file_location("check_ppa_revision", PPA_PATH)
ppa = importlib.util.module_from_spec(PPA_SPEC)
assert PPA_SPEC.loader is not None
PPA_SPEC.loader.exec_module(ppa)

SERIES = "https://api.launchpad.net/devel/ubuntu/{}"


def build(series: str, state: str, created: str) -> dict:
    return {
        "title": f"amd64 build of wayexpand in ubuntu {series}",
        "buildstate": state,
        "datecreated": created,
        "distro_series_link": SERIES.format(series),
        "arch_tag": "amd64",
    }


class LaunchpadBuildTests(unittest.TestCase):
    def test_newest_success_after_failures_passes(self):
        records = [
            build("resolute", "Failed to build", "2026-11-20T21:00:00+00:00"),
            build("resolute", "Successfully built", "2026-11-21T21:00:00+00:00"),
        ]
        self.assertEqual(checker.failures(records), [])

    def test_newest_failure_fails_even_after_older_success(self):
        records = [
            build("resolute", "Successfully built", "2026-11-19T21:00:00+00:00"),
            build("resolute", "Failed to build", "2026-11-20T21:00:00+00:00"),
        ]
        self.assertEqual(
            [b["buildstate"] for b in checker.failures(records)],
            ["Failed to build"],
        )

    def test_each_series_is_judged_separately(self):
        records = [
            build("resolute", "Successfully built", "2026-11-20T21:00:00+00:00"),
            build("stonking", "Dependency wait", "2026-11-20T21:00:00+00:00"),
        ]
        self.assertEqual(
            [checker.series_key(b) for b in checker.failures(records)],
            ["stonking/amd64"],
        )

    def test_unfinished_builds_defer_to_the_previous_result(self):
        records = [
            build("resolute", "Failed to build", "2026-11-20T21:00:00+00:00"),
            build("resolute", "Currently building", "2026-11-21T21:00:00+00:00"),
            build("stonking", "Successfully built", "2026-11-20T21:00:00+00:00"),
            build("stonking", "Build for superseded Source", "2026-11-21T21:00:00+00:00"),
        ]
        self.assertEqual(
            [checker.series_key(b) for b in checker.failures(records)],
            ["resolute/amd64"],
        )

    def test_series_no_longer_built_are_not_judged(self):
        records = [
            build("jammy", "Failed to build", "2026-09-16T14:00:00+00:00"),
            build("resolute", "Successfully built", "2026-11-20T21:00:00+00:00"),
        ]
        self.assertEqual(checker.failures(records), [])
        _, retired = checker.active(checker.newest_finished(records))
        self.assertEqual(retired, ["jammy/amd64"])

    def test_log_filter_keeps_failure_lines(self):
        lines = [
            "test result: ok. 4 passed",
            "test fonts::tests::x ... FAILED",
            "thread 'x' panicked at crates/gui/src/fonts.rs:195:9:",
            "make[1]: *** [debian/rules:67: override_dh_auto_test] Error 101",
            "   Compiling wayexpand-gui v1.3.6",
        ]
        kept = [line for line in lines if checker.LOG_FAILURE.search(line)]
        self.assertEqual(kept, lines[1:4])


BINARY = b"\x7fELF...1.3.7-dev+a3db9911f260.src.0123..."


def data_tar(binary=BINARY, path="./usr/bin/wayexpand"):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w") as archive:
        info = tarfile.TarInfo(path)
        info.size = len(binary)
        archive.addfile(info, io.BytesIO(binary))
    return buffer.getvalue()


def zstd_compress(data):
    if ppa.zstd_module is not None:
        return ppa.zstd_module.compress(data)
    if shutil.which("zstd"):
        return subprocess.run(["zstd", "-cq"], input=data, check=True, capture_output=True).stdout
    return None


COMPRESSORS = {
    "data.tar": lambda data: data,
    "data.tar.gz": gzip.compress,
    "data.tar.xz": lzma.compress,
    "data.tar.bz2": bz2.compress,
    "data.tar.zst": zstd_compress,
}


def ar_archive(members):
    out = bytearray(b"!<arch>\n")
    for name, data in members:
        out += f"{name:<16}{0:<12}{0:<6}{0:<6}{100644:<8}{len(data):<10}`\n".encode()
        out += data + (b"\n" if len(data) % 2 else b"")
    return bytes(out)


def deb(data_name, data):
    return ar_archive(
        [("debian-binary", b"2.0\n"), ("control.tar.xz", lzma.compress(data_tar(b"x", "./control"))), (data_name, data)]
    )


class PpaPackageTests(unittest.TestCase):
    def setUp(self):
        self.scratch = Path(tempfile.mkdtemp(prefix="wayexpand-ppa-test-"))
        self.addCleanup(shutil.rmtree, self.scratch)

    def read(self, package):
        path = self.scratch / "package.deb"
        path.write_bytes(package)
        return ppa.binary_from_deb(path, self.scratch)

    def assert_no_children(self):
        with self.assertRaises(ChildProcessError):
            os.waitpid(-1, os.WNOHANG)

    def test_every_debian_data_compression_is_read(self):
        for name, compress in COMPRESSORS.items():
            with self.subTest(name):
                compressed = compress(data_tar())
                if compressed is None:
                    self.skipTest("no zstd available")
                self.assertEqual(self.read(deb(name, compressed)), BINARY)

    def test_zstd_through_the_command_when_python_has_no_module(self):
        if not shutil.which("zstd"):
            self.skipTest("zstd command not installed")
        compressed = zstd_compress(data_tar())
        with mock.patch.object(ppa, "zstd_module", None):
            self.assertEqual(self.read(deb("data.tar.zst", compressed)), BINARY)
        self.assert_no_children()

    def test_oversized_archives_are_stopped_for_every_compression(self):
        # Highly compressible: a few KiB that would unpack to 64 MiB.
        big = data_tar(b"\0" * (64 << 20))
        for name, compress in COMPRESSORS.items():
            with self.subTest(name):
                compressed = compress(big)
                if compressed is None:
                    continue
                with mock.patch.object(ppa, "MAX_DATA_TAR_BYTES", 1 << 20):
                    with self.assertRaisesRegex(ppa.CheckError, "larger than"):
                        self.read(deb(name, compressed))

    def test_an_oversized_zstd_command_output_is_cut_off_and_reaped(self):
        if not shutil.which("zstd"):
            self.skipTest("zstd command not installed")
        compressed = zstd_compress(data_tar(b"\0" * (64 << 20)))
        with mock.patch.object(ppa, "zstd_module", None), mock.patch.object(
            ppa, "MAX_DATA_TAR_BYTES", 1 << 20
        ):
            with self.assertRaisesRegex(ppa.CheckError, "larger than"):
                self.read(deb("data.tar.zst", compressed))
        self.assert_no_children()

    def test_an_oversized_binary_is_refused_before_it_is_read(self):
        with mock.patch.object(ppa, "MAX_BINARY_BYTES", 10):
            with self.assertRaisesRegex(ppa.CheckError, "usr/bin/wayexpand is larger"):
                self.read(deb("data.tar.xz", lzma.compress(data_tar())))

    def test_a_missing_or_unstartable_zstd_command_is_a_check_error(self):
        not_executable = self.scratch / "zstd"
        not_executable.write_text("not a program")
        compressed = b"\x28\xb5\x2f\xfd" + b"\0" * 16
        for command in [str(self.scratch / "missing-zstd"), str(not_executable)]:
            with self.subTest(command), mock.patch.object(ppa, "zstd_module", None), mock.patch.object(
                ppa, "ZSTD_COMMAND", command
            ):
                with self.assertRaisesRegex(ppa.CheckError, "could not be started"):
                    self.read(deb("data.tar.zst", compressed))
        self.assert_no_children()

    def test_a_failing_zstd_command_is_reaped_and_reported(self):
        if not shutil.which("zstd"):
            self.skipTest("zstd command not installed")
        with mock.patch.object(ppa, "zstd_module", None):
            with self.assertRaisesRegex(ppa.CheckError, "could not be unpacked"):
                self.read(deb("data.tar.zst", b"not zstd at all"))
        self.assert_no_children()

    def test_malformed_packages_are_check_errors(self):
        good = lzma.compress(data_tar())
        cases = {
            "not an ar archive": b"PK\x03\x04 a zip file",
            "member past the end": deb("data.tar.xz", good)[:-100],
            "malformed header": b"!<arch>\n" + b"x" * 60,
            "no data archive": ar_archive([("debian-binary", b"2.0\n")]),
            "unsupported compression": deb("data.tar.lz4", b"whatever"),
            "corrupt xz": deb("data.tar.xz", b"\xfd7zXZ\0 corrupt"),
            "corrupt gzip": deb("data.tar.gz", b"\x1f\x8b corrupt"),
            "corrupt bzip2": deb("data.tar.bz2", b"BZh9 corrupt"),
            "truncated xz": deb("data.tar.xz", good[: len(good) // 2]),
            "truncated gzip": deb("data.tar.gz", gzip.compress(data_tar())[:40]),
            "not a tar archive": deb("data.tar", b"x" * 2048),
            "no binary": deb("data.tar", data_tar(path="./usr/bin/other")),
        }
        for case, package in cases.items():
            with self.subTest(case):
                with self.assertRaises(ppa.CheckError):
                    self.read(package)

    def test_one_series_failing_never_hides_the_others(self):
        def check(owner, archive, repo, series, ref, max_behind):
            if series == "broken":
                raise ValueError("unexpected gh output")
            return f"{series}: fine", True

        with mock.patch.object(ppa, "check_series", check), mock.patch.object(
            ppa, "ppa_from_manifest", return_value=("o", "a")
        ), mock.patch.object(ppa, "repository", return_value="o/r"), mock.patch(
            "sys.argv", ["check", "--series", "broken", "good"]
        ), mock.patch("builtins.print") as printed:
            self.assertEqual(ppa.main(), 1)
        lines = [call.args[0] for call in printed.call_args_list]
        self.assertEqual(lines, ["broken: could not check: unexpected gh output", "good: fine"])

    def test_unexpected_compare_output_is_a_per_series_failure(self):
        result = subprocess.CompletedProcess([], 0, stdout="garbage\n", stderr="")
        with mock.patch.object(ppa, "newest_binary", return_value=("1", "2026", "u")), mock.patch.object(
            ppa, "download"
        ), mock.patch.object(ppa, "binary_from_deb", return_value=BINARY), mock.patch.object(
            ppa.subprocess, "run", return_value=result
        ):
            with self.assertRaises(ValueError):
                ppa.check_series("o", "a", "o/r", "resolute", "main", 0)

    def test_every_page_is_read(self):
        link = f"{ppa.API}/ubuntu/resolute/amd64"
        pages = {
            "first": {"entries": [], "next_collection_link": "second"},
            "second": {
                "entries": [
                    {"distro_arch_series_link": link, "date_published": "2026-12-01", "self_link": "old",
                     "binary_package_version": "1"},
                    {"distro_arch_series_link": link, "date_published": "2026-12-14", "self_link": "new",
                     "binary_package_version": "2"},
                ]
            },
        }

        def get_json(url):
            if url.endswith("?ws.op=binaryFileUrls"):
                return [f"{url.split('?')[0]}.deb"]
            return pages["second" if url == "second" else "first"]

        with mock.patch.object(ppa, "get_json", get_json):
            self.assertEqual(ppa.newest_binary("o", "a", "resolute"), ("2", "2026-12-14", "new.deb"))


if __name__ == "__main__":
    unittest.main()
