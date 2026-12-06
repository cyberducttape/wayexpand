#!/bin/sh
# Retry APT commands only when Ubuntu archive access fails transiently. APT
# update can exit successfully even when it ignored indexes that it could not
# download, so inspect its output as well as its exit status.
set -eu

if [ "$#" -eq 0 ]; then
    printf 'usage: %s update | <apt-get arguments...>\n' "$0" >&2
    exit 2
fi

max_attempts=${WAYEXPAND_APT_ATTEMPTS:-3}
retry_delay=${WAYEXPAND_APT_RETRY_DELAY:-2}
case "$max_attempts" in
    '' | *[!0-9]*) printf '%s\n' 'WAYEXPAND_APT_ATTEMPTS must be a positive integer' >&2; exit 2 ;;
esac
[ "$max_attempts" -gt 0 ] || {
    printf '%s\n' 'WAYEXPAND_APT_ATTEMPTS must be a positive integer' >&2
    exit 2
}

log=$(mktemp "${TMPDIR:-/tmp}/wayexpand-apt.XXXXXX")
trap 'rm -f -- "$log"' EXIT HUP INT TERM
network_errors='Connection failed|Connection timed out|Could not connect|Temporary failure resolving|Could not wait for server fd|Failed to fetch|Some index files failed to download'

has_network_error() {
    grep -Eq "$network_errors" "$log"
}

run_update() {
    attempt=1
    while :; do
        if apt-get update >"$log" 2>&1; then
            status=0
        else
            status=$?
        fi
        if [ "$status" -eq 0 ] && ! has_network_error; then
            cat "$log"
            return 0
        fi
        cat "$log" >&2
        if ! has_network_error || [ "$attempt" -ge "$max_attempts" ]; then
            [ "$status" -ne 0 ] || status=1
            return "$status"
        fi
        printf 'Transient Ubuntu archive failure; refreshing indexes (%s/%s).\n' \
            "$attempt" "$max_attempts" >&2
        sleep "$retry_delay"
        attempt=$((attempt + 1))
    done
}

if [ "$1" = update ]; then
    run_update
    exit $?
fi

attempt=1
while :; do
    if apt-get "$@" >"$log" 2>&1; then
        status=0
    else
        status=$?
    fi
    if [ "$status" -eq 0 ] && ! has_network_error; then
        cat "$log"
        exit 0
    fi
    cat "$log" >&2
    if ! has_network_error || [ "$attempt" -ge "$max_attempts" ]; then
        [ "$status" -ne 0 ] || status=1
        exit "$status"
    fi
    printf 'Transient Ubuntu archive failure; refreshing indexes and retrying APT (%s/%s).\n' \
        "$attempt" "$max_attempts" >&2
    run_update
    sleep "$retry_delay"
    attempt=$((attempt + 1))
done
