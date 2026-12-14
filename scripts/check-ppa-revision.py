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
import subprocess
import sys
import tarfile
import tempfile
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
API = "https://api.launchpad.net/1.0"
MAX_DEB_BYTES = 200 * 1024 * 1024


def ppa_from_manifest():
    status = json.loads((ROOT / "packaging/release-status.json").read_text())
    name = status["ppa"]["name"]  # ppa:OWNER/NAME
    owner, archive = name.removeprefix("ppa:").split("/", 1)
    return owner, archive


def get_json(url):
    with urllib.request.urlopen(url, timeout=60) as response:
        return json.load(response)


def newest_binary(owner, archive, series):
    query = urllib.parse.urlencode(
        {
            "ws.op": "getPublishedBinaries",
            "binary_name": "wayexpand",
            "exact_match": "true",
            "status": "Published",
            "ws.size": "75",
        }
    )
    entries = [
        entry
        for entry in get_json(f"{API}/~{owner}/+archive/ubuntu/{archive}?{query}")["entries"]
        if entry["distro_arch_series_link"] == f"{API}/ubuntu/{series}/amd64"
    ]
    if not entries:
        return None
    entry = max(entries, key=lambda entry: entry["date_published"] or "")
    # binaryFileUrls exists only in the devel API.
    urls = get_json(entry["self_link"].replace("/1.0/", "/devel/", 1) + "?ws.op=binaryFileUrls")
    debs = [url for url in urls if url.endswith(".deb")]
    return entry["binary_package_version"], entry["date_published"], debs[0] if debs else None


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


def embedded_binary(deb_url, scratch):
    deb = scratch / "package.deb"
    with urllib.request.urlopen(deb_url, timeout=300) as response, deb.open("wb") as out:
        copied = 0
        while chunk := response.read(1 << 20):
            copied += len(chunk)
            if copied > MAX_DEB_BYTES:
                raise SystemExit(f"{deb_url} is larger than expected")
            out.write(chunk)
    members = subprocess.run(
        ["ar", "t", str(deb)], check=True, capture_output=True, text=True
    ).stdout.split()
    data = next((member for member in members if member.startswith("data.tar")), None)
    if data is None:
        raise SystemExit(f"{deb_url} has no data archive")
    raw = subprocess.run(["ar", "p", str(deb), data], check=True, capture_output=True).stdout
    if data.endswith(".zst"):
        raw = subprocess.run(["zstd", "-dc"], input=raw, check=True, capture_output=True).stdout
    tar_path = scratch / "data.tar"
    tar_path.write_bytes(raw)
    with tarfile.open(tar_path) as archive:
        member = archive.getmember("./usr/bin/wayexpand")
        if not member.isfile():
            raise SystemExit("usr/bin/wayexpand is not a regular file")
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
        found = newest_binary(owner, archive, series)
        if found is None or found[2] is None:
            print(f"{series}: no published amd64 package")
            healthy = False
            continue
        version, published, url = found
        with tempfile.TemporaryDirectory(prefix="wayexpand-ppa-check-") as scratch:
            binary = embedded_binary(url, Path(scratch))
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
