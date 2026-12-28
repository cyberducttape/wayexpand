# Release procedure

WayExpand releases are created from annotated version tags. The canonical form
is the bare `X.Y.Z` that every release has used (`1.3.3` through `1.3.6`); the
release workflow also accepts `vX.Y.Z`. Use one form per version, never both.
The release
workflow rejects a mismatch before publishing artifacts if the tag does not
match all package metadata:

- the workspace version in `Cargo.toml`
- the version in `debian/changelog`
- `PKGBUILD`
- `wayexpand.spec`
- the AppStream release metadata
- the IBus component metadata

The CLI also embeds the commit identity. Clean builds from an exact `v<version>`
tag report the release version; other Git builds report the package version with
`-dev+<short-sha>`. Source archives without Git metadata retain the package
version and report an `unknown` commit, so release evidence should always retain
the generated artifact metadata.

The second check exists because Launchpad's PPA builds key off
`debian/changelog`, not the git tag or `Cargo.toml` — a tag that only
bumped `Cargo.toml` shipped a stale Launchpad build more than once before
this check was added. Bump both in the same commit you tag.

The release workflow uses the pinned Rust 1.96.0 toolchain and separately
checks the declared Rust 1.92 MSRV in CI. A release must not depend on
whichever `stable` toolchain happens to be installed on the runner; update the
workflow pin deliberately when changing the release compiler.

## Preparation

1. Run the complete verification suite from
   [DEVELOPMENT.md](DEVELOPMENT.md) (see Release Process section).
   A stable release must not contain an ignored test documenting a known
   production bug. Any intentionally ignored test must name an explicitly
   accepted issue and release disposition; otherwise it is a release blocker.
2. Run the isolated release smoke test:

   ```sh
   bash scripts/test-release.sh
   ```

3. Run a 24-hour daemon soak on the release candidate (72 hours for a major
   release). The compositor-independent soak uses paced synthetic input,
   configuration reloads, control requests, and controlled daemon restarts
   every six hours by default; it records resource samples and control latency
   and fails if memory or open descriptors keep growing after warmup. Every
   resource row records the verified daemon PID; the script checks `/proc/<pid>/exe`
   so a supervising shell cannot be sampled as if it were the daemon. It does
   not replace the real-session lifecycle exercises in
   [INTEGRATION_TESTING.md](INTEGRATION_TESTING.md). CI runs the same script
   for 3 minutes and separately tests restart cycles.

   ```sh
   SOAK_SECONDS=86400 \
     SOAK_REPORT_DIR="target/soak-$(date -u +%Y%m%dT%H%M%SZ)" \
     bash scripts/soak-daemon.sh
   ```

4. Review the support boundary in
   [`docs/SUPPORT_MATRIX.md`](SUPPORT_MATRIX.md).
5. Review the `Unreleased` entries in `CHANGELOG.md`; add a short
   `### Highlights` list at the top for larger releases. The next step turns
   them into the version's section and refuses to run when there are none.
6. Run `./scripts/prepare-release.sh <version>`. It updates the workspace,
   changelogs, distro metadata, AppStream, and the IBus component, records a
   local source archive checksum, and creates the complete maintainer-authored
   commit and tag. The release workflow publishes `wayexpand-<version>.PKGBUILD`
   with the checksum of the archive it builds, because gzip versions compress
   the same tree differently. Review the generated release
   section before publishing; no post-tag metadata edits are expected.
7. Regenerate `Cargo.lock` if dependency versions changed, then run the
   release checks again. Keep `fuzz/Cargo.lock` on the same versions: copy
   `Cargo.lock` over it and run `cargo metadata --format-version 1` in
   `fuzz/`, which adds only the fuzz-only crates.

## Publish

```sh
git tag -a v<version> -m "WayExpand <version>"
git push origin v<version>
```

Tags may be written `v<version>` or `<version>`; both trigger the workflow.

The release workflow runs the full CI verification suite (`ci.yml`) and the
real-compositor certification workflow. Certification decides what the release
may claim, not whether it ships: once CI passes, the workflow builds the Linux
x86_64 and aarch64 binaries with the locked dependency graph and publishes the
end-user packages and source archives. **No route is currently declared
production-eligible**, so the certification job is skipped (as it is when
the `CERTIFICATION_RUNNER_TOKEN` secret is missing) and the release notes open
with a "Not compositor-certified" notice. A release is described as
certified only when the certification job succeeds. The current compatibility
candidates are listed in [CERTIFICATION.md](CERTIFICATION.md).
When manually dispatched with a `launchpad_series` input, it also produces an
unsigned Debian source package from the vendored archive targeted to that
Ubuntu series. It intentionally does not guess a suite during tag-push
releases. The source package is not automatically uploaded: the maintainer
must sign its `.changes` file and upload it only to Ubuntu series whose
builders satisfy the Rust MSRV. See [PACKAGING.md](PACKAGING.md) for the
current Launchpad restrictions and signing commands.

To republish artifacts for an existing tag, use the workflow's manual
dispatch and enter that tag in the `release_ref` field (for example,
`v1.2.0`). This is the recovery path when a GitHub release exists but its
artifacts were not uploaded; it checks out and verifies the selected tag and
produces the same vendored source archive required by Launchpad.

Release archives must be created by the release workflow or with
`git archive`/`scripts/generate-release-tarballs.sh`. Do not run `tar` on a
working checkout: that can include `.git/` metadata and build outputs such as
`target/`. The release workflow verifies that published archives contain no
`.git/` directory.

Do not use `git bundle` as a release archive. A bundle is a Git transport and
backup artifact; it intentionally contains repository history and can be much
larger than the source tree. Use the clean source tarball for source
distribution, or the vendored tarball for offline builds. A quick local check
is:

```sh
git archive --format=tar --prefix="wayexpand-${VERSION}/" HEAD^{tree} \
  | gzip -n > "wayexpand-${VERSION}.tar.gz"
if tar -tzf "wayexpand-${VERSION}.tar.gz" \
    | grep -E '(^|/)\.git(/|$)' >/dev/null; then
  echo 'unexpected Git metadata in archive' >&2
  exit 1
fi
```

**Binary archive** (for end users):
- `wayexpand-<version>-linux-<arch>.tar.gz` for `x86_64` and `aarch64`, each
  containing prebuilt binaries, systemd units, the desktop entry, application
  icon, example configuration, current operational documentation, license,
  security policy, and installation scripts. Only current documentation is
  shipped.
- Matching SHA256 checksum: `wayexpand-<version>-linux-<arch>.tar.gz.sha256`
- Matching Cargo dependency inventory:
  `wayexpand-<version>-linux-<arch>.cargo-metadata.json`

The binary archive packager fixes file ordering, ownership, permissions, and
timestamps; `SOURCE_DATE_EPOCH` controls the normalized timestamp and defaults
to `0`. `scripts/test-release.sh` packages the same built payload under two
different caller umasks and compares the resulting archives byte-for-byte.
This checks deterministic archive assembly on one host; it does not prove that
independent compiler/toolchain environments produce identical binaries.

**Source archives** (for distributions and offline builds):
- `wayexpand-<version>.tar.gz` (clean source with Cargo.lock; no vendored source config or `vendor/`)
  - Recommended for AUR, Copr, and distributions that build from source
  - Contains tracked project sources; Cargo downloads dependencies from crates.io during build
  - Build systems add `cargo vendor vendor/` as needed
  - SHA256: `wayexpand-<version>.tar.gz.sha256`

- `wayexpand-<version>-vendored.tar.gz` (includes vendored dependencies)
  - For Launchpad PPA and offline/air-gapped builds
  - Includes dependencies for offline builds; archive size varies with the locked dependency graph
  - `CARGO_NET_OFFLINE=true` builds work without internet
  - SHA256: `wayexpand-<version>-vendored.tar.gz.sha256`

- Debian source package (`wayexpand_<version>-<revision>_source.changes` and
  companion `.dsc`, `.orig.tar.gz`, `.debian.tar.xz`, and `.buildinfo` files)
  - Generated from the vendored archive when `launchpad_series` is set on a
    manual Release workflow dispatch
  - Unsigned until the maintainer signs it with the Launchpad upload key

The Launchpad recipe must use the `launchpad-vendored` branch published by
`scripts/publish-launchpad-branch.sh`, or an equivalent source upload
containing both `vendor/` and `.cargo/config.toml`. The checked-in recipe
definition is [`launchpad/wayexpand.recipe`](../launchpad/wayexpand.recipe).
Publish the branch after each release, then configure the Launchpad recipe to
use that branch. It must not build the clean Git checkout: Launchpad builders
do not have reliable crates.io access, and Debian packaging fails closed
rather than attempting a network dependency download.

The Sync Launchpad workflow mirrors `main` and every tag to Launchpad on each
push to `main`. It never rewrites a tag that already exists there, so moving a
release tag on GitHub makes every later sync fail at the tag step, before the
`launchpad-vendored` branch is published. The failure prints the tag and the
commit Launchpad has. To replace that one tag, run the workflow manually on
`main` with `replace_tag` set to the tag and `replace_tag_launchpad_commit`
set to that commit. The push is leased on Launchpad's current tag ref, so a
concurrent change there makes it fail instead of being overwritten.

The workflow pins every GitHub Action to a full commit SHA. Do not replace
those pins with moving version tags during release-workflow maintenance.

## Tarball distribution

**For package maintainers:**

| Target | Tarball | Build | Notes |
|--------|---------|-------|-------|
| AUR | `wayexpand-<version>.tar.gz` | `cargo build --release --locked` | Build system adds `cargo vendor vendor/` automatically |
| Copr (Fedora) | `wayexpand-<version>-vendored.tar.gz` | `cargo build --release --frozen` | Vendored Source0 is required because the spec builds offline |
| Launchpad PPA | `wayexpand-<version>-vendored.tar.gz` | `dpkg-buildpackage -b` | Debian rules invoke the declared Cargo toolchain directly and use the vendored archive offline |
| Source distribution | `wayexpand-<version>.tar.gz` | Any | Registry access required; no project source replacement config |
| Offline build | `wayexpand-<version>-vendored.tar.gz` | `CARGO_NET_OFFLINE=true` | All dependencies included, no network required |

Uncertified builds go through the separate experimental channel described in
[Packaging](PACKAGING.md#experimental-builds), never through this release
workflow: certified releases keep the compositor certification gate.

Do not call a release stable while [`docs/SUPPORT_MATRIX.md`](SUPPORT_MATRIX.md)
still marks key pass-through or a compositor's coverage as unsupported or
experimental. Release notes must name known backend limitations and any
configuration migration behavior.

## Verification after publishing

Download both binary archives and their checksums, then verify and inspect
each architecture:

```sh
printf 'Release version (without v): '
read -r version
for arch in x86_64 aarch64; do
  archive="wayexpand-${version}-linux-${arch}.tar.gz"
  sha256sum --check "${archive}.sha256"
  tar -tzf "$archive"
done
```

The `.sha256` files provide integrity checks, not publisher identity. Verify
the GitHub release attestation when one is published, and verify the release
tag is the signed/expected commit before installing. The Cargo metadata JSON
is an SBOM-style dependency inventory; compare it with the source archive and
retain it with your deployment record.

Install only from a verified release artifact. Keep the previous binary and
configuration backup available until the new service has passed
`"$HOME/.local/bin/wayexpand" doctor --json` (or `wayexpand doctor --json`
when `~/.local/bin` is on `PATH`) and a real expansion test.

```sh
printf 'Release version (without v): '
read -r version
arch="$(uname -m)"
archive="wayexpand-${version}-linux-${arch}.tar.gz"
tar -xzf "$archive"
cd "${archive%.tar.gz}"
./scripts/install-release.sh
"$HOME/.local/bin/wayexpand" explain-backend
# Enable the selected service explicitly; do not implicitly enable
# input-method-v2 because unsupported non-text keys may be lost.
```

To remove a release-tarball or source-tree installation later, run
`scripts/uninstall-user.sh` (pass `--purge` to also delete the configuration
directory). If evdev access was enabled, this removes user files only; revoke
raw-input privileges separately with
`sudo scripts/install-evdev-permissions.sh --uninstall` or the distro helper
`sudo wayexpand-install-evdev-access --uninstall`.
