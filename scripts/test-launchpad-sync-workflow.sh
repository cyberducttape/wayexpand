#!/usr/bin/env bash
# Verify the safety invariants of the Launchpad mirror workflow.
set -euo pipefail

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
workflow="$project_dir/.github/workflows/main.yml"

# Published trees lack .git, so preserve the upstream revision in Debian
# metadata and pass it into every Cargo build.
expected_source_commit="source_commit=\$(git -C \"\$project_dir\" rev-parse --short=12 HEAD)"
expected_sha_export="WAYEXPAND_BUILD_SHA=\$(build_sha)"
expected_release_export="WAYEXPAND_BUILD_RELEASE_VERSION=\$(build_release_version)"
expected_release_tag="release_tag=\$(git -C \"\$project_dir\" describe --tags --exact-match"
expected_release_status="release_inputs_status=\$(git -C \"\$project_dir\" status --porcelain=v1"
grep -F -- "$expected_source_commit" \
    "$project_dir/scripts/publish-launchpad-branch.sh" >/dev/null
grep -F -- 'debian/wayexpand-build-sha' \
    "$project_dir/scripts/publish-launchpad-branch.sh" >/dev/null
grep -F -- "$expected_sha_export" "$project_dir/debian/rules" >/dev/null
grep -F -- "$expected_release_export" "$project_dir/debian/rules" >/dev/null
grep -F -- 'debian/wayexpand-build-sha' \
    "$project_dir/scripts/generate-release-tarballs.sh" >/dev/null
grep -F -- 'debian/wayexpand-build-version' \
    "$project_dir/scripts/generate-release-tarballs.sh" >/dev/null
grep -F -- "$expected_release_tag" \
    "$project_dir/scripts/generate-release-tarballs.sh" >/dev/null
grep -F -- "$expected_release_status" \
    "$project_dir/scripts/generate-release-tarballs.sh" >/dev/null

expected_group="group: launchpad-sync-\${{ github.repository }}"
main_guard="if [ \"\$GITHUB_REF\" = \"refs/heads/main\" ]; then"
tag_message="Skipping Launchpad main update for \$GITHUB_REF; syncing tags only."
main_lease="--force-with-lease=\"refs/heads/main:\$launchpad_main\""
probe_timeout="response=\"\$(timeout --signal=TERM --kill-after=10s 45s ssh"
probe_connect_timeout="-o ConnectTimeout=15 -o ServerAliveInterval=15 -o ServerAliveCountMax=3"
grep -F -- 'for attempt in 1 2 3 4 5; do' "$workflow" >/dev/null
grep -F -- 'push_status=$?' "$workflow" >/dev/null
grep -F -- "$expected_group" "$workflow" >/dev/null
grep -F -- 'cancel-in-progress: false' "$workflow" >/dev/null
# The job also vendors and publishes the launchpad-vendored build branch.
grep -F -- 'timeout-minutes: 60' "$workflow" >/dev/null
grep -F -- "$main_guard" "$workflow" >/dev/null
grep -F -- "$tag_message" "$workflow" >/dev/null
grep -F -- "$main_lease" "$workflow" >/dev/null
grep -F -- "$probe_timeout" "$workflow" >/dev/null
grep -F -- "$probe_connect_timeout" "$workflow" >/dev/null

# Authorization probing also retries transient Launchpad SSH failures instead
# of aborting before the already-retried push phase can run.
probe_line=$(grep -nF -- '- name: Verify Launchpad SSH authorization' "$workflow" | cut -d: -f1)
push_line=$(grep -nF -- '- name: Push GitHub main to Launchpad' "$workflow" | cut -d: -f1)
test -n "$probe_line" -a -n "$push_line"
sed -n "$probe_line,$((push_line - 1))p" "$workflow" | grep -F -- 'for attempt in 1 2 3 4 5; do' >/dev/null
sed -n "$probe_line,$((push_line - 1))p" "$workflow" | grep -F -- "sleep \$((attempt * 10))" >/dev/null
sed -n "$probe_line,$((push_line - 1))p" "$workflow" | grep -F -- 'after five attempts' >/dev/null

# A failed Launchpad ref lookup must be retried too; otherwise a transient
# path-translation timeout exits before the branch and push retry loops.
grep -F -- 'retry_ls_remote() {' "$workflow" >/dev/null
grep -F -- 'retry_ls_remote launchpad refs/heads/main' "$workflow" >/dev/null
grep -F -- 'retry_ls_remote --tags launchpad' "$workflow" >/dev/null
grep -F -- "Launchpad ref query attempt \$attempt failed" "$workflow" >/dev/null
grep -F -- 'timeout --signal=TERM --kill-after=15s 45s' "$workflow" >/dev/null
query_line=$(grep -nF -- 'retry_ls_remote() {' "$workflow" | cut -d: -f1)
push_retry_line=$(grep -nF -- 'retry_push() {' "$workflow" | cut -d: -f1)
test -n "$query_line" -a -n "$push_retry_line"
sed -n "$query_line,$((push_retry_line - 1))p" "$workflow" | grep -F -- 'for attempt in 1 2 3 4 5 6 7; do' >/dev/null
sed -n "$query_line,$((push_retry_line - 1))p" "$workflow" | grep -F -- "if [ \"\$attempt\" -lt 7 ]; then" >/dev/null
push_step=$(grep -nF -- '- name: Push GitHub main to Launchpad' "$workflow" | cut -d: -f1)
vendored_step=$(grep -nF -- '- name: Publish the vendored Launchpad build branch' "$workflow" | cut -d: -f1)
test -n "$push_step" -a -n "$vendored_step"
sed -n "$push_step,$((vendored_step - 1))p" "$workflow" | grep -F -- 'for attempt in 1 2 3 4 5; do' >/dev/null
sed -n "$push_step,$((vendored_step - 1))p" "$workflow" | grep -F -- "if [ \"\$attempt\" -lt 5 ]; then" >/dev/null

# Both main push forms must remain inside the branch guard. The two push lines
# must occur after the guard and before the tag-only branch, so nested `if`
# blocks cannot accidentally move one of them outside the protection.
guard_line=$(grep -nF -- "$main_guard" "$workflow" | cut -d: -f1)
first_push=$(grep -nF -- 'HEAD:refs/heads/main' "$workflow" | sed -n '1p' | cut -d: -f1)
second_push=$(grep -nF -- 'HEAD:refs/heads/main' "$workflow" | sed -n '2p' | cut -d: -f1)
tag_branch=$(grep -nF -- "$tag_message" "$workflow" | cut -d: -f1)
test -n "$guard_line" -a -n "$first_push" -a -n "$second_push" -a -n "$tag_branch"
test "$guard_line" -lt "$first_push"
test "$first_push" -lt "$second_push"
test "$second_push" -lt "$tag_branch"
test "$(grep -Fc -- 'HEAD:refs/heads/main' "$workflow")" -eq 2

# The vendored build branch is published only for main, never from a tag's
# detached HEAD. The publisher classifies failures and retries only transient
# network failures, avoiding repeated vendoring after an auth or Git error.
publish_step="- name: Publish the vendored Launchpad build branch"
publish_line=$(grep -nF -- "$publish_step" "$workflow" | cut -d: -f1)
test -n "$publish_line"
sed -n "$((publish_line + 1))p" "$workflow" | grep -F -- "if: github.ref == 'refs/heads/main'" >/dev/null
sed -n "$publish_line,\$p" "$workflow" | grep -F -- 'bash scripts/publish-launchpad-branch.sh' >/dev/null
summary_pattern="Launchpad build branch launchpad-vendored is current with GitHub main at"
sed -n "$publish_line,\$p" "$workflow" | grep -F -- "$summary_pattern" >/dev/null
grep -F -- "category='Cargo dependency vendoring failure'" \
    "$project_dir/scripts/publish-launchpad-branch.sh" >/dev/null
grep -F -- "category='Launchpad authentication or authorization failure'" \
    "$project_dir/scripts/publish-launchpad-branch.sh" >/dev/null
grep -F -- "category='Git publication failure'" \
    "$project_dir/scripts/publish-launchpad-branch.sh" >/dev/null
grep -F -- "category='network timeout or transient Launchpad connection failure'" \
    "$project_dir/scripts/publish-launchpad-branch.sh" >/dev/null
return_pattern="return \"\$status\""
grep -F -- "$return_pattern" "$project_dir/scripts/publish-launchpad-branch.sh" >/dev/null
grep -F -- 'is current with GitHub source' \
    "$project_dir/scripts/publish-launchpad-branch.sh" >/dev/null

# Exercise the publisher's stable failure classes without contacting Launchpad
# or downloading crates. Fake only Cargo/network Git commands; local Git still
# builds the archive and the temporary publication tree normally.
test_root=$(mktemp -d "${TMPDIR:-/tmp}/wayexpand-launchpad-test.XXXXXXXX")
trap 'rm -rf "$test_root"' EXIT
mkdir -p "$test_root/bin"
real_git=$(command -v git)
cat >"$test_root/bin/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [ "${FAKE_CARGO_MODE:-success}" = network ]; then
    printf '%s\n' 'operation timed out while downloading a crate' >&2
    exit 101
fi
if [ "${FAKE_CARGO_MODE:-success}" = failure ]; then
    printf '%s\n' 'simulated invalid package source' >&2
    exit 9
fi
mkdir -p vendor/test-crate
printf '%s\n' '[package]' 'name = "test-crate"' >vendor/test-crate/Cargo.toml
printf '%s\n' '[source.crates-io]' 'replace-with = "vendored-sources"'
EOF
cat >"$test_root/bin/git" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [ -n "${FAKE_LAUNCHPAD_URL:-}" ] && [[ " $* " == *' remote get-url '* ]]; then
    printf '%s\n' "$FAKE_LAUNCHPAD_URL"
    exit 0
fi
if [ "${FAKE_GIT_MODE:-success}" = auth ] && [[ " $* " == *' ls-remote '* ]]; then
    printf '%s\n' 'Permission denied (publickey).' >&2
    exit 128
fi
if [ "${FAKE_GIT_MODE:-success}" = publish ] && [[ " $* " == *' push '* ]]; then
    printf '%s\n' 'rejected: stale lease or non-fast-forward update' >&2
    exit 1
fi
exec "$WAYEXPAND_TEST_REAL_GIT" "$@"
EOF
cat >"$test_root/bin/sleep" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
chmod +x "$test_root/bin/cargo" "$test_root/bin/git" "$test_root/bin/sleep"
export PATH="$test_root/bin:$PATH"
export WAYEXPAND_TEST_REAL_GIT="$real_git"

if FAKE_CARGO_MODE=failure \
    bash "$project_dir/scripts/publish-launchpad-branch.sh" \
        --output "$test_root/vendor-failure" >"$test_root/vendor.log" 2>&1; then
    exit 1
else
    status=$?
fi
test "$status" -eq 20
grep -F -- 'Cargo dependency vendoring failure' "$test_root/vendor.log" >/dev/null

if FAKE_CARGO_MODE=network \
    bash "$project_dir/scripts/publish-launchpad-branch.sh" \
        --output "$test_root/network-failure" >"$test_root/network.log" 2>&1; then
    exit 1
else
    status=$?
fi
test "$status" -eq 75
grep -F -- 'network timeout or transient Launchpad connection failure' \
    "$test_root/network.log" >/dev/null

if FAKE_CARGO_MODE=success FAKE_GIT_MODE=auth LAUNCHPAD_REMOTE=origin \
    bash "$project_dir/scripts/publish-launchpad-branch.sh" \
        >"$test_root/auth.log" 2>&1; then
    exit 1
else
    status=$?
fi
test "$status" -eq 21
grep -F -- 'Launchpad authentication or authorization failure' \
    "$test_root/auth.log" >/dev/null

if FAKE_CARGO_MODE=success FAKE_GIT_MODE=publish LAUNCHPAD_REMOTE=origin \
    bash "$project_dir/scripts/publish-launchpad-branch.sh" \
        >"$test_root/publish.log" 2>&1; then
    exit 1
else
    status=$?
fi
test "$status" -eq 22
grep -F -- 'Git publication failure' "$test_root/publish.log" >/dev/null

# A successful publication pushes the vendored publication tree, never the
# project checkout's HEAD: the branch must carry vendor/, the Cargo source
# replacement and the revision stamp debian/rules requires. Publish to a
# local bare repository twice; the second run must find nothing to publish.
"$real_git" init --quiet --bare "$test_root/launchpad.git"
for run in first second; do
    FAKE_CARGO_MODE=success FAKE_LAUNCHPAD_URL="$test_root/launchpad.git" \
        bash "$project_dir/scripts/publish-launchpad-branch.sh" \
        >"$test_root/success-$run.log" 2>&1
done
grep -F -- 'Published launchpad-vendored' "$test_root/success-first.log" >/dev/null
grep -F -- 'nothing to publish' "$test_root/success-second.log" >/dev/null
published=$("$real_git" -C "$test_root/launchpad.git" rev-parse refs/heads/launchpad-vendored)
test "$published" != "$("$real_git" -C "$project_dir" rev-parse HEAD)"
"$real_git" -C "$test_root/launchpad.git" cat-file -e \
    "$published:vendor/test-crate/Cargo.toml"
"$real_git" -C "$test_root/launchpad.git" cat-file -e "$published:.cargo/config.toml"
test "$("$real_git" -C "$test_root/launchpad.git" show "$published:debian/wayexpand-build-sha")" \
    = "$("$real_git" -C "$project_dir" rev-parse --short=12 HEAD)"

# A divergent Launchpad tag is refused unless a manual run names that tag and
# the commit Launchpad has now; the replacement is then leased on the tag ref.
# The patterns below are literal workflow text, not expansions.
# shellcheck disable=SC2016
{
grep -F -- "echo 'Refusing to overwrite a divergent existing tag.' >&2" "$workflow" >/dev/null
grep -F -- 'REPLACE_TAG: ${{ inputs.replace_tag }}' "$workflow" >/dev/null
grep -F -- '[[ "$replace_expected" =~ ^[0-9a-f]{40}$ ]]' "$workflow" >/dev/null
replace_line=$(grep -nF -- 'if [ "$tag" = "$replace_tag" ] && [ "$remote_commit" = "$replace_expected" ]; then' "$workflow" | cut -d: -f1)
refuse_line=$(grep -nF -- "echo 'Refusing to overwrite a divergent existing tag.' >&2" "$workflow" | cut -d: -f1)
test -n "$replace_line" -a -n "$refuse_line"
test "$(grep -cF -- '"+refs/tags/' "$workflow")" -eq 1
forced_line=$(grep -nF -- '"+refs/tags/$tag:refs/tags/$tag"' "$workflow" | cut -d: -f1)
lease_line=$(grep -nF -- '--force-with-lease="refs/tags/$tag:$remote_ref"' "$workflow" | cut -d: -f1)
test -n "$forced_line" -a -n "$lease_line"
test "$replace_line" -lt "$lease_line" -a "$lease_line" -lt "$forced_line" -a "$forced_line" -lt "$refuse_line"
}

printf '%s\n' 'Launchpad workflow safety contract passed'
