#!/usr/bin/env python3
"""Render public package availability statements from packaging/release-status.json."""

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
STATUS = json.loads((ROOT / "packaging/release-status.json").read_text())
START = "<!-- generated-install-status:start -->"
END = "<!-- generated-install-status:end -->"


def validate_status():
    if not STATUS.get("audited_on"):
        raise SystemExit("release-status manifest has no audit date")
    release = STATUS.get("latest_github_release", {})
    if not release.get("version") or not isinstance(release.get("published"), bool):
        raise SystemExit("release-status manifest has invalid GitHub release metadata")
    if release.get("channel") not in {"experimental-preview", "stable"}:
        raise SystemExit("release-status manifest must identify the GitHub release channel")
    if not isinstance(release.get("binary_assets_published"), bool):
        raise SystemExit("release-status manifest must state binary asset availability")
    ppa = STATUS.get("ppa", {})
    if not ppa.get("architectures") or not ppa.get("series"):
        raise SystemExit("release-status manifest has incomplete PPA metadata")
    allowed_states = {"current", "stale", "unavailable"}
    for series, entry in ppa["series"].items():
        state = entry.get("status")
        version = entry.get("version")
        if state not in allowed_states:
            raise SystemExit(f"invalid PPA status for {series}: {state!r}")
        if (state == "unavailable") != (version is None):
            raise SystemExit(f"PPA version/status mismatch for {series}")
        if state != "unavailable" and not version:
            raise SystemExit(f"PPA version is missing for {series}")
        # A version number alone hides a daily build that stopped updating:
        # record when the published build's source was taken and whether
        # newer builds succeed. Only a series whose latest build succeeded
        # may be called current.
        if state != "unavailable":
            snapshot = entry.get("snapshot")
            if not isinstance(snapshot, str) or not re.fullmatch(r"\d{4}-\d{2}-\d{2}", snapshot):
                raise SystemExit(f"PPA snapshot date (YYYY-MM-DD) is missing for {series}")
            build = entry.get("latest_build")
            if build not in {"succeeded", "failing", "not-built"}:
                raise SystemExit(f"invalid PPA latest_build for {series}: {build!r}")
            if state == "current" and build != "succeeded":
                raise SystemExit(f"PPA series {series} cannot be current while its latest build is {build}")
            # The commit compiled into the published package, as
            # scripts/check-ppa-revision.py reports it.
            commit = entry.get("source_commit")
            if commit is not None and not re.fullmatch(r"[0-9a-f]{12}", commit):
                raise SystemExit(f"PPA source_commit for {series} must be 12 hex digits")
    for field in (
        "fedora_copr_published",
        "arch_aur_submitted",
        "physical_desktop_certification",
        "upgrade_from_previous_package_tested",
    ):
        if not isinstance(STATUS.get(field), bool):
            raise SystemExit(f"release-status manifest must define {field} as a boolean")
    matrix = STATUS.get("upgrade_test_matrix")
    if not isinstance(matrix, list) or not matrix:
        raise SystemExit("release-status manifest must define the package upgrade test matrix")
    required = {
        "previous-release-to-current",
        "user-customization-preserved",
        "uninstall-reinstall",
        "running-daemon-activated",
        "gnome-ibus-upgrade",
        "interrupted-package-upgrade",
    }
    seen = set()
    for scenario in matrix:
        scenario_id = scenario.get("scenario")
        if scenario_id not in required or scenario_id in seen:
            raise SystemExit(f"invalid or duplicate package upgrade scenario: {scenario_id!r}")
        seen.add(scenario_id)
        if scenario.get("status") not in {"ci-pending", "passed", "not-tested"}:
            raise SystemExit(f"invalid upgrade test status for {scenario_id}: {scenario.get('status')!r}")
        if not scenario.get("scope") or not scenario.get("expected"):
            raise SystemExit(f"upgrade scenario {scenario_id} needs scope and expected behavior")
    if seen != required:
        raise SystemExit(f"upgrade test matrix is missing scenarios: {sorted(required - seen)}")


def render_readme():
    ppa = STATUS["ppa"]
    current = ", ".join(
        f"{series} ({ppa['architectures'][0]})"
        for series, entry in ppa["series"].items()
        if entry["status"] == "current"
    )
    def stale_text(series, entry):
        failing = ", newer builds failing" if entry["latest_build"] == "failing" else ""
        commit = f" commit {entry['source_commit']}" if entry.get("source_commit") else ""
        return f"{series} ({entry['version']} built from {entry['snapshot']}{commit} source{failing})"

    stale = ", ".join(
        stale_text(series, entry)
        for series, entry in ppa["series"].items()
        if entry["status"] == "stale"
    )
    unavailable = ", ".join(
        series
        for series, entry in ppa["series"].items()
        if entry["status"] == "unavailable"
    )
    release = STATUS["latest_github_release"]
    if not release["published"]:
        release_text = f"GitHub release {release['version']} is not published yet."
    elif release["binary_assets_published"]:
        release_text = (
            f"GitHub {release['channel']} release {release['version']} has prebuilt binaries with "
            "checksums (`.tar.gz`, `.deb`, `.rpm`)."
        )
    else:
        release_text = f"GitHub release {release['version']} has no uploaded binary assets."
    sentences = [release_text]
    if current:
        sentences.append(f"PPA {ppa['status']} for {current}.")
    if stale:
        sentences.append(
            f"PPA packages for {stale} lag behind; prefer the GitHub release there."
        )
    if unavailable:
        sentences.append(f"No PPA packages are published for {unavailable}.")
    copr = "published" if STATUS["fedora_copr_published"] else "not published yet"
    sentences.append(f"Fedora Copr: {copr}.")
    return (
        f"**Package availability (audited {STATUS['audited_on']}):** "
        + " ".join(sentences)
        + " Package availability is separate from desktop certification."
    )


def render_packaging():
    release = STATUS["latest_github_release"]
    ppa = STATUS["ppa"]
    lines = [
        f"**Publication status from the shared manifest (audited {STATUS['audited_on']}):** "
        f"GitHub {release['channel']} release {release['version']} binary assets published: {release['binary_assets_published']}. "
        f"Launchpad PPA: {ppa['status']} for {human_join(ppa['architectures'])}.",
        "",
        "| Distribution | PPA package status | Source snapshot | Latest build |",
        "|---|---|---|---|",
    ]
    for series, entry in ppa["series"].items():
        version = entry["version"] or "not published"
        snapshot = entry.get("snapshot") or "—"
        build = entry.get("latest_build") or "—"
        lines.append(f"| {series} | {version} — {entry['status']} | {snapshot} | {build} |")
    lines.extend([
        "",
        f"Fedora Copr published: {STATUS['fedora_copr_published']}; "
        f"Arch AUR submitted: {STATUS['arch_aur_submitted']}. "
        f"Package CI targets: {', '.join(STATUS['package_ci_targets'])}. "
        f"Physical desktop certification: {STATUS['physical_desktop_certification']}. "
        f"Previous-package upgrade CI passed: {STATUS['upgrade_from_previous_package_tested']}.",
        "",
        "| Upgrade scenario | Scope | Status | Expected behavior |",
        "|---|---|---|---|",
    ])
    for scenario in STATUS["upgrade_test_matrix"]:
        lines.append(
            f"| {scenario['scenario']} | {scenario['scope']} | {scenario['status']} | "
            f"{scenario['expected']} |"
        )
    return "\n".join(lines)


def ppa_current_series():
    return [
        series
        for series, entry in STATUS["ppa"]["series"].items()
        if entry["status"] == "current"
    ]


def ppa_behind_text():
    """Why the PPA is not recommended now, from its newest series."""
    newest = [
        entry
        for entry in STATUS["ppa"]["series"].values()
        if entry["status"] == "stale" and entry["latest_build"] == "failing"
    ]
    if newest:
        snapshot = max(entry["snapshot"] for entry in newest)
        return f"built from the {snapshot} source; newer builds are failing"
    return "not up to date"


def render_status_row():
    release = STATUS["latest_github_release"]
    if STATUS["ppa"]["series"] and ppa_current_series():
        ppa = "Ubuntu 26.04+ amd64 daily PPA"
    else:
        ppa = f"Ubuntu daily PPA behind ({ppa_behind_text()})"
    copr = "Fedora Copr repository" if STATUS["fedora_copr_published"] else "no Fedora Copr repository yet"
    certification = (
        "physically certified" if STATUS["physical_desktop_certification"] else "certification pending"
    )
    assets = (
        f"Prebuilt `.tar.gz`, `.deb` and `.rpm` with checksums on GitHub release {release['version']}"
        if release["published"] and release["binary_assets_published"]
        else f"GitHub release {release['version']} has no prebuilt packages"
    )
    return f"| Distribution packages | {assets}; {ppa}; {copr}; {certification} |"


def human_join(items):
    """Join names as prose: "A", "A and B", "A, B and C"."""
    items = list(items)
    if len(items) <= 2:
        return " and ".join(items)
    return ", ".join(items[:-1]) + " and " + items[-1]


def render_install_table():
    latest = "[latest GitHub release](https://github.com/cyberducttape/wayexpand/releases/latest)"
    rows = [
        "| Your system | Install with |",
        "| --- | --- |",
        f"| Debian, Ubuntu (amd64) | the `.deb` from the {latest} |",
        f"| Fedora and other RPM distributions (x86_64) | the `.rpm` from the {latest} |",
        "| Any distribution, x86_64 or aarch64 | the [release archive](#release-archive) (`.tar.gz`), installed for your user |",
    ]
    current = ppa_current_series()
    if current:
        rows.append(
            f"| {human_join(current)} (amd64), daily builds | the [WayExpand PPA](#ubuntu-ppa) |"
        )
    else:
        rows.append(
            f"| Ubuntu, daily builds | not recommended right now: the [WayExpand PPA](#ubuntu-ppa) is behind ({ppa_behind_text()}); use the `.deb` above |"
        )
    rows.append(
        "| Anything else, or to build it yourself | [a source build](#build-from-source), about five minutes |"
    )
    return "\n".join(rows)


def render_ppa_section():
    ppa = STATUS["ppa"]
    current = ppa_current_series()
    served = human_join(current) if current else "Ubuntu 26.04 (Resolute) and newer"
    text = (
        f"The PPA publishes {ppa['status']} for {served} on "
        f"{human_join(ppa['architectures'])}. Ubuntu 24.04 cannot be served yet because "
        "its archive has no Rust 1.92; build from source there."
    )
    if not current:
        text = (
            f"**The PPA is behind right now:** its packages were {ppa_behind_text()}, so they "
            "lack recent fixes. Use the `.deb` from the latest GitHub release until this notice "
            "is gone.\n\n" + text
        )
    return text


SECTIONS = {
    "README.md": [
        ("generated-install-status", lambda: render_readme()),
        ("generated-install-table", render_install_table),
        ("generated-ppa-section", render_ppa_section),
    ],
    "docs/PACKAGING.md": [("generated-install-status", lambda: render_packaging())],
}


def replace(path, generated, name="generated-install-status", text=None):
    start_marker = f"<!-- {name}:start -->"
    end_marker = f"<!-- {name}:end -->"
    text = path.read_text() if text is None else text
    before, start, rest = text.partition(start_marker)
    if not start:
        raise SystemExit(f"missing {name} marker in {path}")
    _, end, after = rest.partition(end_marker)
    if not end:
        raise SystemExit(f"missing {name} end marker in {path}")
    return before + start_marker + "\n" + generated + "\n" + end_marker + after


def replace_status_row(text):
    lines = text.split("\n")
    rows = [index for index, line in enumerate(lines) if line.startswith("| Distribution packages |")]
    if len(rows) != 1:
        raise SystemExit("README.md must have exactly one Distribution packages status row")
    lines[rows[0]] = render_status_row()
    return "\n".join(lines)


def main():
    validate_status()
    write = "--write" in __import__("sys").argv
    stale = []
    for relative, sections in SECTIONS.items():
        path = ROOT / relative
        updated = path.read_text()
        for name, renderer in sections:
            updated = replace(path, renderer(), name, updated)
        if relative == "README.md":
            updated = replace_status_row(updated)
        if updated != path.read_text():
            if write:
                path.write_text(updated)
            else:
                stale.append(relative)
    if stale:
        raise SystemExit("generated install status is stale: " + ", ".join(stale))
    print("generated installation status is current")


if __name__ == "__main__":
    main()
