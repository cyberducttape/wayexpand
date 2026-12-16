#!/bin/sh
# Install Debian/Ubuntu packages on a CI runner: apt-get update, then
# apt-get install -y with the given arguments.
#
# Hosted runners start their own apt and dpkg work (unattended upgrades,
# image agents) and their archive mirrors are sometimes mid-sync. Either
# fails an otherwise healthy job ("Could not get lock /var/lib/dpkg/lock",
# "Unable to locate package" after an incomplete index update). Wait for
# the dpkg lock, and retry the update and install a few times before
# failing the job.
#
# The runner image also adds third-party repositories this project never
# installs from. When packages.microsoft.com refuses its index (it has
# answered 403 for whole days), and nothing else failed, that source is set
# aside for this job and the update retried; any other failed index still
# fails the update.
#
# Usage: scripts/ci-apt-install.sh [apt-get install options] PACKAGE...
set -eu

if [ "$#" -eq 0 ]; then
    printf 'usage: %s [apt-get install options] PACKAGE...\n' "$0" >&2
    exit 2
fi

if [ "$(id -u)" -eq 0 ]; then
    sudo=
else
    sudo=sudo
fi

lock_wait='DPkg::Lock::Timeout=300'
# Overridable only so scripts/test-ci-apt-install.sh can use a fake tree.
sources_dir=${WAYEXPAND_APT_SOURCES_DIR:-/etc/apt/sources.list.d}
update_log=$(mktemp)
trap 'rm -f "$update_log"' EXIT

# Set aside the image's packages.microsoft.com sources when they are the
# only indexes that failed to download. Prints nothing and fails otherwise.
set_aside_failing_microsoft_sources() {
    failed=$(grep -E '^(E: Failed to fetch|Err:)' "$update_log" || true)
    [ -n "$failed" ] || return 1
    printf '%s\n' "$failed" | grep -qv 'packages\.microsoft\.com' && return 1
    found=1
    for source in "$sources_dir"/*.list "$sources_dir"/*.sources; do
        [ -f "$source" ] || continue
        grep -q 'packages\.microsoft\.com' "$source" || continue
        # shellcheck disable=SC2086 # $sudo is empty or one word
        $sudo mv "$source" "$source.wayexpand-disabled"
        printf 'set aside %s: packages.microsoft.com refused its index\n' "$source" >&2
        found=0
    done
    return "$found"
}

attempts=3
attempt=1
while :; do
    # shellcheck disable=SC2086 # $sudo is empty or one word
    # Error-Mode=any: an index that failed to download fails the update
    # instead of leaving a partial package list behind.
    # shellcheck disable=SC2086 # $sudo is empty or one word
    if $sudo apt-get -o "$lock_wait" -o APT::Update::Error-Mode=any update >"$update_log" 2>&1; then
        cat "$update_log"
        # shellcheck disable=SC2086 # $sudo is empty or one word
        if $sudo apt-get -o "$lock_wait" install -y "$@"; then
            exit 0
        fi
    else
        cat "$update_log"
        if set_aside_failing_microsoft_sources; then
            continue
        fi
    fi
    if [ "$attempt" -ge "$attempts" ]; then
        printf 'apt-get failed %s times; giving up\n' "$attempts" >&2
        exit 1
    fi
    delay=$((attempt * 15))
    printf 'apt-get failed (attempt %s of %s); retrying in %s s\n' \
        "$attempt" "$attempts" "$delay" >&2
    sleep "$delay"
    attempt=$((attempt + 1))
done
