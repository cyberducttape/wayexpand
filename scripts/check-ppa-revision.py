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
import json
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.parse
import urllib.request
from pathlib import Path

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


def copy_bounded(source, destination, limit, what):
    """Copy a stream to a file, failing once it passes `limit` bytes."""
    copied = 0
    while chunk := source.read(1 << 20):
        copied += len(chunk)
        if copied > limit:
            raise CheckError(f"{what} is larger than {limit} bytes")
        destination.write(chunk)


def embedded_binary(deb_url, scratch):
    deb = scratch / "package.deb"
    request = urllib.request.Request(deb_url, headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(request, timeout=300) as response, deb.open("wb") as out:
        copy_bounded(response, out, MAX_DEB_BYTES, "the package")
    members = subprocess.run(
        ["ar", "t", str(deb)], check=True, capture_output=True, text=True
    ).stdout.split()
    data = next((member for member in members if member.startswith("data.tar")), None)
    if data is None:
        raise CheckError("the package has no data archive")
    # Stream the data archive (decompressed if needed) to disk with a cap,
    # never holding it whole in memory.
    tar_path = scratch / "data.tar"
    extract = subprocess.Popen(["ar", "p", str(deb), data], stdout=subprocess.PIPE)
    decompress = None
    stream = extract.stdout
    if data.endswith(".zst"):
        if shutil.which("zstd") is None:
            extract.kill()
            raise CheckError("zstd is needed to read this package")
        decompress = subprocess.Popen(["zstd", "-dc"], stdin=extract.stdout, stdout=subprocess.PIPE)
        extract.stdout.close()
        stream = decompress.stdout
    elif not data.endswith(".tar"):
        extract.kill()
        raise CheckError(f"unsupported data archive {data}")
    processes = [process for process in (decompress, extract) if process is not None]
    try:
        with tar_path.open("wb") as out:
            copy_bounded(stream, out, MAX_DATA_TAR_BYTES, "the unpacked data archive")
    except BaseException:
        # Stopped early (too large, or interrupted): end the pipeline.
        for process in processes:
            process.kill()
        raise
    finally:
        stream.close()
        for process in processes:
            process.wait()
    if extract.returncode != 0 or (decompress is not None and decompress.returncode != 0):
        raise CheckError("the data archive could not be unpacked")
    with tarfile.open(tar_path) as archive:
        try:
            member = archive.getmember("./usr/bin/wayexpand")
        except KeyError:
            raise CheckError("the package has no usr/bin/wayexpand") from None
        if not member.isfile():
            raise CheckError("usr/bin/wayexpand is not a regular file")
        if member.size > MAX_BINARY_BYTES:
            raise CheckError(f"usr/bin/wayexpand is larger than {MAX_BINARY_BYTES} bytes")
        return archive.extractfile(member).read()


# build-info's version: `X.Y.Z-dev+<commit12>[.src.<digest>]`, and
# `--version` output `(commit <commit12>)`.
BUILD_COMMIT = re.compile(rb"(?:-dev\+|\(commit )([0-9a-f]{12})")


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
            found = newest_binary(owner, archive, series)
            if found is None or found[2] is None:
                print(f"{series}: no published amd64 package")
                healthy = False
                continue
            version, published, url = found
            with tempfile.TemporaryDirectory(prefix="wayexpand-ppa-check-") as scratch:
                binary = embedded_binary(url, Path(scratch))
        except (CheckError, OSError, ValueError, subprocess.CalledProcessError, tarfile.TarError) as error:
            # One series failing must not hide the others' results.
            print(f"{series}: could not check: {error}")
            healthy = False
            continue
        commits = sorted({match.decode() for match in BUILD_COMMIT.findall(binary)})
        label = f"{series}: {version} (published {published[:10]})"
        if len(commits) != 1:
            print(f"{label}: no single build commit found ({commits or 'none'})")
            healthy = False
            continue
        commit = commits[0]
        distance = behind(repo, commit, args.ref)
        if distance is None:
            print(f"{label} was built from {commit}, which is not in {args.ref}")
            healthy = False
        else:
            print(f"{label} was built from {commit}, {distance} commits behind {args.ref}")
            healthy &= distance <= args.max_behind
    return 0 if healthy else 1


if __name__ == "__main__":
    sys.exit(main())
