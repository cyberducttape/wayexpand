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
attempts=3
attempt=1
while :; do
    # shellcheck disable=SC2086 # $sudo is empty or one word
    # Error-Mode=any: an index that failed to download fails the update
    # instead of leaving a partial package list behind.
    if $sudo apt-get -o "$lock_wait" -o APT::Update::Error-Mode=any update &&
        $sudo apt-get -o "$lock_wait" install -y "$@"; then
        exit 0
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
