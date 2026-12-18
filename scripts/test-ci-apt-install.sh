#!/bin/sh
# Exercise scripts/ci-apt-install.sh with a fake apt-get and sources tree.
set -eu
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/sources"
# The fake apt-get fails `update` with $FAKE_FAILURE for as long as any
# listed source still names packages.microsoft.com (or always, for an
# Ubuntu failure), and records each call.
cat >"$work/bin/apt-get" <<'FAKE'
#!/bin/sh
for arg; do last=$arg; done
case " $* " in
*" update "*)
    echo "update" >>"$WORK/calls"
    if [ "$FAKE_FAILURE" = ubuntu ] ||
        { [ "$FAKE_FAILURE" = microsoft ] && grep -qs packages.microsoft.com "$WORK"/sources/*.list; }; then
        if [ "$FAKE_FAILURE" = ubuntu ]; then host=archive.ubuntu.com; else host=packages.microsoft.com; fi
        echo "Err:6 https://$host/ubuntu resolute InRelease"
        echo "E: Failed to fetch https://$host/ubuntu/dists/resolute/InRelease  403  Forbidden"
        exit 100
    fi ;;
*) echo "install $last" >>"$WORK/calls" ;;
esac
FAKE
printf '#!/bin/sh\nexec "$@"\n' >"$work/bin/sudo"
printf '#!/bin/sh\n' >"$work/bin/sleep"
chmod +x "$work/bin/"*

run() {
    rm -f "$work/calls" "$work/sources/"*
    echo "deb https://packages.microsoft.com/ubuntu/26.04/prod resolute main" >"$work/sources/microsoft-prod.list"
    echo "deb http://archive.ubuntu.com/ubuntu resolute main" >"$work/sources/ubuntu.list"
    WORK=$work FAKE_FAILURE=$1 WAYEXPAND_APT_SOURCES_DIR="$work/sources" PATH="$work/bin:$PATH" \
        sh "$root/scripts/ci-apt-install.sh" some-package >"$work/out" 2>&1
}

fail() { printf 'FAIL: %s\n' "$1" >&2; cat "$work/out" >&2; exit 1; }

run none || fail "a healthy update failed"
[ "$(cat "$work/calls")" = "update
install some-package" ] || fail "healthy run made unexpected calls"

run microsoft || fail "a refusing Microsoft source failed the install"
[ -f "$work/sources/microsoft-prod.list.wayexpand-disabled" ] || fail "the Microsoft source was not set aside"
[ -f "$work/sources/ubuntu.list" ] || fail "the Ubuntu source was touched"
grep -q "install some-package" "$work/calls" || fail "nothing was installed"

if run ubuntu; then fail "a failing Ubuntu index was ignored"; fi
[ -f "$work/sources/microsoft-prod.list" ] || fail "a source was set aside for an Ubuntu failure"
[ "$(grep -c update "$work/calls")" = 3 ] || fail "an Ubuntu failure was not retried three times"

echo "ci-apt-install tests passed"
