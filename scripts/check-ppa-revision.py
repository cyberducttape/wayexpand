#!/usr/bin/env python3
"""Report which commit the PPA's published packages were built from.

A successful Launchpad sync only shows the build branch was published; the
packages users install can still be an old snapshot. For each Ubuntu series
this downloads the newest published amd64 `wayexpand` package, unpacks it in
a private temporary directory (never running anything from it), reads the
build version compiled into `usr/bin/wayexpand` by build-info (for example
`1.3.7-dev+a97d37aede5d.src.<digest>`), and asks GitHub (through `gh`) how
far that commit is behind `main`.

Usage: scripts/check-ppa-revision.py [--ref main] [--series resolute ...]
           [--max-behind N]
Exit status: 0 when every checked series is built from a commit of the ref
at most N commits behind it (default 0: the current tip), 1 otherwise.
"""

import argparse
import bz2
import json
import lzma
import re
import subprocess
import sys
import tarfile
import tempfile
import urllib.parse
import urllib.request
import zlib
from pathlib import Path

try:  # Python 3.14+
    from compression import zstd as zstd_module
except ImportError:
    zstd_module = None

ROOT = Path(__file__).resolve().parent.parent
# The devel API filters by architecture series on the server, orders by
# date and offers binaryFileUrls; 1.0 does none of these.
API = "https://api.launchpad.net/devel"
USER_AGENT = "wayexpand-ppa-revision-check"
MAX_DEB_BYTES = 200 * 1024 * 1024
# The unpacked data archive and the binary read from it: far above any real
# package, and low enough that a hostile or broken one cannot fill memory or
# the disk.
MAX_DATA_TAR_BYTES = 1024 * 1024 * 1024
MAX_BINARY_BYTES = 256 * 1024 * 1024
# Pages of Launchpad results to read before concluding a series has nothing.
MAX_PAGES = 20
# Used for .zst data archives when Python has no zstd module.
ZSTD_COMMAND = "zstd"
CHUNK = 1 << 20


class CheckError(Exception):
    """A failure for one series; the others are still checked."""


def ppa_from_manifest():
    status = json.loads((ROOT / "packaging/release-status.json").read_text())
    name = status["ppa"]["name"]  # ppa:OWNER/NAME
    owner, archive = name.removeprefix("ppa:").split("/", 1)
    return owner, archive


def get_json(url):
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(request, timeout=60) as response:
        return json.load(response)


def newest_binary(owner, archive, series):
    """The newest published amd64 package for `series`, or None.

    Launchpad filters by architecture series and orders by date, newest
    first. Every page is still checked (up to MAX_PAGES), so a long
    publication history can never hide a series behind the first page.
    """
    series_link = f"{API}/ubuntu/{series}/amd64"
    query = urllib.parse.urlencode(
        {
            "ws.op": "getPublishedBinaries",
            "binary_name": "wayexpand",
            "exact_match": "true",
            "status": "Published",
            "distro_arch_series": series_link,
            "order_by_date": "true",
            "ws.size": "50",
        }
    )
    url = f"{API}/~{owner}/+archive/ubuntu/{archive}?{query}"
    newest = None
    for _ in range(MAX_PAGES):
        page = get_json(url)
        for entry in page.get("entries", []):
            if entry.get("distro_arch_series_link") != series_link:
                continue
            if newest is None or (entry.get("date_published") or "") > (
                newest.get("date_published") or ""
            ):
                newest = entry
        url = page.get("next_collection_link")
        if not url:
            break
    else:
        raise CheckError(f"more than {MAX_PAGES} pages of published packages")
    if newest is None:
        return None
    urls = get_json(newest["self_link"] + "?ws.op=binaryFileUrls")
    debs = [url for url in urls if url.endswith(".deb")]
    return newest["binary_package_version"], newest["date_published"], debs[0] if debs else None


def repository():
    return subprocess.run(
        ["gh", "repo", "view", "--json", "nameWithOwner", "-q", ".nameWithOwner"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()


def behind(repo, commit, ref):
    """Commits `ref` has that `commit` lacks, or None if `commit` is not in it."""
    result = subprocess.run(
        [
            "gh", "api", f"repos/{repo}/compare/{commit}...{ref}",
            "-q", '.status + " " + (.behind_by|tostring) + " " + (.ahead_by|tostring)',
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        return None
    status, behind_by, ahead_by = result.stdout.split()
    # "ahead": ref descends from commit; "identical": the same commit.
    return int(ahead_by) if status in {"ahead", "identical"} and behind_by == "0" else None


class BoundedWriter:
    """Writes to a file, failing once more than `limit` bytes were written."""

    def __init__(self, out, limit, what):
        self.out, self.limit, self.what, self.written = out, limit, what, 0

    def write(self, data):
        self.written += len(data)
        if self.written > self.limit:
            raise CheckError(f"{self.what} is larger than {self.limit} bytes")
        self.out.write(data)


def download(url, destination):
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(request, timeout=300) as response, destination.open("wb") as out:
        writer = BoundedWriter(out, MAX_DEB_BYTES, "the package")
        while chunk := response.read(CHUNK):
            writer.write(chunk)


def data_member(deb):
    """(name, offset, size) of the package's data.tar* member.

    A .deb is an ar archive; reading it here avoids running ar on
    untrusted input and checks every header against the file's size.
    """
    total = deb.stat().st_size
    with deb.open("rb") as source:
        if source.read(8) != b"!<arch>\n":
            raise CheckError("the package is not an ar archive")
        offset = 8
        while offset + 60 <= total:
            source.seek(offset)
            header = source.read(60)
            if header[58:60] != b"`\n":
                raise CheckError("the package has a malformed archive header")
            name = header[0:16].decode("ascii", "replace").strip().rstrip("/")
            try:
                size = int(header[48:58].decode("ascii").strip())
            except ValueError:
                raise CheckError("the package has a malformed member size") from None
            start = offset + 60
            if size < 0 or start + size > total:
                raise CheckError("a package member runs past the end of the file")
            if name.startswith("data.tar"):
                return name, start, size
            offset = start + size + (size & 1)
    raise CheckError("the package has no data archive")


def member_chunks(source, size):
    remaining = size
    while remaining:
        chunk = source.read(min(CHUNK, remaining))
        if not chunk:
            raise CheckError("the data archive is truncated")
        remaining -= len(chunk)
        yield chunk


def zlib_gzip():
    return zlib.decompressobj(wbits=zlib.MAX_WBITS | 16)


# Streaming decompressors with a bounded output per call, by suffix.
DECOMPRESSORS = {
    "data.tar.gz": zlib_gzip,
    "data.tar.xz": lzma.LZMADecompressor,
    "data.tar.lzma": lambda: lzma.LZMADecompressor(format=lzma.FORMAT_ALONE),
    "data.tar.bz2": bz2.BZ2Decompressor,
}


# What the decompressors raise for corrupt input (bz2 raises OSError).
DECOMPRESSION_ERRORS = (lzma.LZMAError, zlib.error, EOFError, OSError) + (
    (zstd_module.ZstdError,) if zstd_module is not None else ()
)


def decompress_in_process(decompressor, chunks, writer):
    """Feed `chunks` through `decompressor`, writing at most CHUNK bytes per
    call so a small input that expands enormously is stopped by `writer`
    without ever being held in memory."""
    is_zlib = not hasattr(decompressor, "needs_input")
    for chunk in chunks:
        if decompressor.eof:
            break
        writer.write(decompressor.decompress(chunk, CHUNK))
        while not decompressor.eof:
            if is_zlib:
                if not decompressor.unconsumed_tail:
                    break
                writer.write(decompressor.decompress(decompressor.unconsumed_tail, CHUNK))
            else:
                if decompressor.needs_input:
                    break
                writer.write(decompressor.decompress(b"", CHUNK))
    if not decompressor.eof:
        raise CheckError("the data archive is truncated")


def decompress_with_command(member_path, writer):
    """Decompress a zstd file with the zstd command. The process is always
    ended and reaped, whether it finishes, fails, or is cut off because its
    output passed the limit."""
    try:
        process = subprocess.Popen(
            [ZSTD_COMMAND, "-dcq", "--", str(member_path)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        )
    except OSError as error:
        raise CheckError(f"zstd is needed to read this package and could not be started ({error})") from None
    try:
        while chunk := process.stdout.read(CHUNK):
            writer.write(chunk)
    except BaseException:
        # Cut off (output too large) or interrupted: end it now.
        process.kill()
        raise
    finally:
        process.stdout.close()
        process.wait()
    if process.returncode != 0:
        raise CheckError("the data archive could not be unpacked")


def unpack_data_archive(deb, scratch):
    """Write the package's uncompressed data archive to `scratch`, bounded."""
    name, offset, size = data_member(deb)
    tar_path = scratch / "data.tar"
    with deb.open("rb") as source, tar_path.open("wb") as out:
        source.seek(offset)
        writer = BoundedWriter(out, MAX_DATA_TAR_BYTES, "the unpacked data archive")
        chunks = member_chunks(source, size)
        try:
            if name == "data.tar":
                for chunk in chunks:
                    writer.write(chunk)
            elif name in DECOMPRESSORS:
                decompress_in_process(DECOMPRESSORS[name](), chunks, writer)
            elif name == "data.tar.zst" and zstd_module is not None:
                decompress_in_process(zstd_module.ZstdDecompressor(), chunks, writer)
            elif name == "data.tar.zst":
                member_path = scratch / "data.tar.zst"
                with member_path.open("wb") as member:
                    for chunk in chunks:
                        member.write(chunk)
                decompress_with_command(member_path, writer)
            else:
                raise CheckError(f"unsupported data archive {name}")
        except DECOMPRESSION_ERRORS as error:
            raise CheckError(f"the data archive could not be unpacked ({error})") from None
    return tar_path


def binary_from_deb(deb, scratch):
    """The bytes of usr/bin/wayexpand in a downloaded package."""
    tar_path = unpack_data_archive(deb, scratch)
    try:
        with tarfile.open(tar_path, mode="r:") as archive:
            try:
                member = archive.getmember("./usr/bin/wayexpand")
            except KeyError:
                raise CheckError("the package has no usr/bin/wayexpand") from None
            if not member.isfile():
                raise CheckError("usr/bin/wayexpand is not a regular file")
            if member.size > MAX_BINARY_BYTES:
                raise CheckError(f"usr/bin/wayexpand is larger than {MAX_BINARY_BYTES} bytes")
            return archive.extractfile(member).read()
    except tarfile.TarError as error:
        raise CheckError(f"the data archive is not a valid tar archive ({error})") from None


# build-info's version: `X.Y.Z-dev+<commit12>[.src.<digest>]`, and
# `--version` output `(commit <commit12>)`.
BUILD_COMMIT = re.compile(rb"(?:-dev\+|\(commit )([0-9a-f]{12})")


def check_series(owner, archive, repo, series, ref, max_behind):
    """Check one series; returns (report line, healthy)."""
    found = newest_binary(owner, archive, series)
    if found is None or found[2] is None:
        return f"{series}: no published amd64 package", False
    version, published, url = found
    with tempfile.TemporaryDirectory(prefix="wayexpand-ppa-check-") as scratch:
        deb = Path(scratch) / "package.deb"
        download(url, deb)
        binary = binary_from_deb(deb, Path(scratch))
    commits = sorted({match.decode() for match in BUILD_COMMIT.findall(binary)})
    label = f"{series}: {version} (published {(published or '')[:10]})"
    if len(commits) != 1:
        return f"{label}: no single build commit found ({commits or 'none'})", False
    commit = commits[0]
    distance = behind(repo, commit, ref)
    if distance is None:
        return f"{label} was built from {commit}, which is not in {ref}", False
    return (
        f"{label} was built from {commit}, {distance} commits behind {ref}",
        distance <= max_behind,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--ref", default="main")
    parser.add_argument("--series", nargs="*", default=["resolute", "stonking"])
    parser.add_argument("--max-behind", type=int, default=0)
    args = parser.parse_args()
    owner, archive = ppa_from_manifest()
    repo = repository()
    healthy = True
    for series in args.series:
        try:
            line, ok = check_series(owner, archive, repo, series, args.ref, args.max_behind)
        except Exception as error:  # noqa: BLE001 - one series never hides the others
            line, ok = f"{series}: could not check: {error}", False
        print(line, flush=True)
        healthy &= ok
    return 0 if healthy else 1


if __name__ == "__main__":
    sys.exit(main())
