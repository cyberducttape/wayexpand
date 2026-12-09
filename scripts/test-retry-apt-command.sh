#!/bin/sh
set -eu

script_directory=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
temporary_root=$(mktemp -d "${TMPDIR:-/tmp}/wayexpand-apt-retry-test.XXXXXX")
cleanup() {
    rm -f -- "$temporary_root/apt-get" \
        "$temporary_root/update-count" "$temporary_root/install-count"
    rmdir -- "$temporary_root"
}
trap cleanup EXIT HUP INT TERM

cat >"$temporary_root/apt-get" <<'MOCK'
#!/bin/sh
set -eu
# The production helper supplies apt network settings before the subcommand.
while [ "${1:-}" = -o ]; do
    [ "$#" -ge 2 ] || exit 2
    shift 2
done
command=$1
shift
case "$command" in
    update)
        count=0
        [ ! -f "$WAYEXPAND_APT_TEST_ROOT/update-count" ] ||
            count=$(cat "$WAYEXPAND_APT_TEST_ROOT/update-count")
        count=$((count + 1))
        printf '%s\n' "$count" >"$WAYEXPAND_APT_TEST_ROOT/update-count"
        if [ "$count" -eq 1 ]; then
            printf '%s\n' 'W: Some index files failed to download.'
        else
            printf '%s\n' 'indexes refreshed'
        fi
        ;;
    install)
        count=0
        [ ! -f "$WAYEXPAND_APT_TEST_ROOT/install-count" ] ||
            count=$(cat "$WAYEXPAND_APT_TEST_ROOT/install-count")
        count=$((count + 1))
        printf '%s\n' "$count" >"$WAYEXPAND_APT_TEST_ROOT/install-count"
        if [ "${1:-}" = timeout-once ] && [ "$count" -eq 3 ]; then
            sleep 1
        fi
        if [ "${1:-}" = permanent-error ]; then
            printf '%s\n' 'E: Unable to locate package permanent-error' >&2
            exit 100
        fi
        if [ "$count" -eq 1 ]; then
            printf '%s\n' 'E: Failed to fetch package.deb Connection failed' >&2
            exit 100
        fi
        printf '%s\n' 'package installed'
        ;;
    *)
        printf 'unexpected apt-get command: %s\n' "$command" >&2
        exit 2
        ;;
esac
MOCK
chmod +x "$temporary_root/apt-get"
export WAYEXPAND_APT_TEST_ROOT="$temporary_root"
export PATH="$temporary_root:$PATH"
export WAYEXPAND_APT_ATTEMPTS=2
export WAYEXPAND_APT_RETRY_DELAY=0

sh "$script_directory/retry-apt-command.sh" update
[ "$(cat "$temporary_root/update-count")" = 2 ] || {
    printf '%s\n' 'partial successful apt-get update was not retried' >&2
    exit 1
}

sh "$script_directory/retry-apt-command.sh" install -y ansible-core
[ "$(cat "$temporary_root/install-count")" = 2 ] || {
    printf '%s\n' 'transient package download failure was not retried' >&2
    exit 1
}
[ "$(cat "$temporary_root/update-count")" = 3 ] || {
    printf '%s\n' 'package download retry did not refresh indexes first' >&2
    exit 1
}

WAYEXPAND_APT_COMMAND_TIMEOUT=0.05s \
    sh "$script_directory/retry-apt-command.sh" install timeout-once
[ "$(cat "$temporary_root/install-count")" = 4 ] || {
    printf '%s\n' 'timed-out package operation was not retried' >&2
    exit 1
}

if sh "$script_directory/retry-apt-command.sh" install permanent-error >/dev/null 2>&1; then
    printf '%s\n' 'permanent APT failure was incorrectly accepted' >&2
    exit 1
fi
[ "$(cat "$temporary_root/install-count")" = 5 ] || {
    printf '%s\n' 'permanent APT failure was incorrectly retried' >&2
    exit 1
}

printf '%s\n' 'APT transient-retry tests passed'
