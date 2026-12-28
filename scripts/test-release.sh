#!/bin/sh
set -eu

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
target_dir=${CARGO_TARGET_DIR:-"$project_dir/target"}
case "$target_dir" in
    /*) ;;
    *) target_dir="$project_dir/$target_dir" ;;
esac
test_root=$(mktemp -d "${TMPDIR:-/tmp}/wayexpand-release-test.XXXXXX")
trap 'rm -rf "$test_root"' EXIT INT TERM
# Never reach the invoking user's real systemd manager or session bus, even
# where a test leaves systemctl unstubbed: any real `systemctl --user` then
# fails instead of stopping or disabling the developer's own services.
isolated_runtime="$test_root/runtime"
mkdir -m 0700 "$isolated_runtime"
export XDG_RUNTIME_DIR="$isolated_runtime"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$isolated_runtime/bus"
# This smoke test exercises configuration and setup in a fresh, non-graphical
# environment. Do not let the desktop session running the test suite change
# route discovery or leak a stale compositor socket into setup's transaction.
unset WAYLAND_DISPLAY WAYLAND_SOCKET DISPLAY XAUTHORITY SWAYSOCK \
    HYPRLAND_INSTANCE_SIGNATURE NIRI_SOCKET LABWC_PID MIRACLESOCK \
    XDG_CURRENT_DESKTOP XDG_SESSION_TYPE XDG_SESSION_DESKTOP

# The source archive is used by release packaging and by PKGBUILD's checksum.
# Keep gzip and archive entry timestamps fixed so rebuilding the same tree is
# byte-for-byte reproducible.
git archive --format=tar --mtime='1970-01-01 00:00:00' \
    --prefix=wayexpand-test/ "HEAD^{tree}" | gzip -n > "$test_root/source-a.tar.gz"
sleep 1
git archive --format=tar --mtime='1970-01-01 00:00:00' \
    --prefix=wayexpand-test/ "HEAD^{tree}" | gzip -n > "$test_root/source-b.tar.gz"
cmp "$test_root/source-a.tar.gz" "$test_root/source-b.tar.gz"
if tar -tzf "$test_root/source-a.tar.gz" | grep -E '(^|/)\.git(/|$)' >/dev/null; then
    printf '%s\n' 'release source archive unexpectedly contains Git metadata' >&2
    exit 1
fi

CARGO_TARGET_DIR="$target_dir" cargo build --locked --release \
    --manifest-path "$project_dir/Cargo.toml" \
    -p wayexpand -p wayexpand-daemon -p action-broker -p wayexpand-ui \
    -p wayexpand-gui -p wayexpand-backend-ibus -p wayexpand-e2e

build_triple=${CARGO_BUILD_TARGET:-$(rustc -vV | sed -n 's/^host: //p')}
case "$build_triple" in
    x86_64-*) release_arch=x86_64 ;;
    aarch64-*) release_arch=aarch64 ;;
    *) printf '%s\n' "unsupported release smoke-test target: $build_triple" >&2; exit 1 ;;
esac
package_output="$test_root/packages"
mkdir -m 0700 "$package_output"
(cd "$project_dir" && umask 077 && \
    CARGO_TARGET_DIR="$target_dir" \
    WAYEXPAND_RELEASE_OUTPUT_DIR="$package_output" \
    SOURCE_DATE_EPOCH=0 \
        scripts/package-release-binaries.sh test "$release_arch")
archive="$package_output/wayexpand-test-linux-$release_arch.tar.gz"
checksum="$archive.sha256"
repeat_output="$test_root/packages-repeat"
mkdir -m 0700 "$repeat_output"
(cd "$project_dir" && umask 002 && \
    CARGO_TARGET_DIR="$target_dir" \
    WAYEXPAND_RELEASE_OUTPUT_DIR="$repeat_output" \
    SOURCE_DATE_EPOCH=0 \
        scripts/package-release-binaries.sh test "$release_arch")
repeat_archive="$repeat_output/wayexpand-test-linux-$release_arch.tar.gz"
cmp "$archive" "$repeat_archive"
invalid_epoch_output="$test_root/packages-invalid-epoch"
mkdir -m 0700 "$invalid_epoch_output"
if (
    cd "$project_dir"
    CARGO_TARGET_DIR="$target_dir" \
    WAYEXPAND_RELEASE_OUTPUT_DIR="$invalid_epoch_output" \
    SOURCE_DATE_EPOCH=not-a-timestamp \
        scripts/package-release-binaries.sh test "$release_arch"
); then
    printf '%s\n' 'release packager accepted an invalid SOURCE_DATE_EPOCH' >&2
    exit 1
fi
[ ! -e "$invalid_epoch_output/wayexpand-test-linux-$release_arch" ]
(
    cd "$package_output"
    sha256sum -c "$(basename -- "$checksum")"
)
archive_listing="$test_root/release-archive.txt"
tar -tzf "$archive" >"$archive_listing"
extracted_archive="$test_root/extracted-release"
mkdir -m 0700 "$extracted_archive"
# -p keeps the archived modes, so the permission checks below test the
# archive, not the caller's umask.
tar -xpzf "$archive" -C "$extracted_archive"
for path in \
    "wayexpand-test-linux-$release_arch/bin/wayexpand" \
    "wayexpand-test-linux-$release_arch/bin/wayexpand-daemon" \
    "wayexpand-test-linux-$release_arch/bin/wayexpand-action-broker" \
    "wayexpand-test-linux-$release_arch/bin/wayexpand-ui" \
    "wayexpand-test-linux-$release_arch/bin/wayexpand-gui" \
    "wayexpand-test-linux-$release_arch/bin/wayexpand-ibus" \
    "wayexpand-test-linux-$release_arch/libexec/wayexpand-certification/bin/wx-e2e-sink" \
    "wayexpand-test-linux-$release_arch/libexec/wayexpand-certification/bin/wx-e2e-type" \
    "wayexpand-test-linux-$release_arch/libexec/wayexpand-certification/bin/wx-e2e-eis-relay" \
    "wayexpand-test-linux-$release_arch/libexec/wayexpand-certification/test-kwin-e2e.sh"; do
    grep -Fxq "$path" "$archive_listing" || {
        printf '%s\n' "release archive is missing $path" >&2
        exit 1
    }
    test -x "$extracted_archive/$path" || {
        printf '%s\n' "release archive entry is not executable: $path" >&2
        exit 1
    }
done
policy_path="wayexpand-test-linux-$release_arch/polkit/org.wayexpand.action.policy"
grep -Fxq "$policy_path" "$archive_listing" || {
    printf '%s\n' "release archive is missing $policy_path" >&2
    exit 1
}
policy_archive_mode=$(tar -tvzf "$archive" -- "$policy_path" | awk 'NR == 1 { print $1 }')
test "$policy_archive_mode" = "-rw-r--r--" || {
    printf '%s\n' "release archive PolicyKit policy must have mode 0644 (got $policy_archive_mode)" >&2
    exit 1
}
grep -F 'id="org.wayexpand.execute-action"' "$extracted_archive/$policy_path" >/dev/null || {
    printf '%s\n' 'release archive PolicyKit policy is invalid' >&2
    exit 1
}
grep -F '<allow_any>no</allow_any>' "$extracted_archive/$policy_path" >/dev/null || {
    printf '%s\n' 'release archive PolicyKit policy permits unauthenticated remote actions' >&2
    exit 1
}
grep -F '<allow_inactive>no</allow_inactive>' "$extracted_archive/$policy_path" >/dev/null || {
    printf '%s\n' 'release archive PolicyKit policy has an unexpected inactive-session default' >&2
    exit 1
}
grep -F '<allow_active>auth_self</allow_active>' "$extracted_archive/$policy_path" >/dev/null || {
    printf '%s\n' 'release archive PolicyKit policy has an unexpected active-session default' >&2
    exit 1
}
test -f "$extracted_archive/$policy_path" || {
    printf '%s\n' "release archive PolicyKit policy is not a regular file: $policy_path" >&2
    exit 1
}
test "$(stat -c '%a' "$extracted_archive/$policy_path")" = 644 || {
    printf '%s\n' "release archive PolicyKit policy has unexpected permissions: $policy_path" >&2
    exit 1
}
desktop_entry="wayexpand-test-linux-$release_arch/desktop/wayexpand.desktop"
grep -Fxq "$desktop_entry" "$archive_listing" || {
    printf '%s\n' "release archive is missing $desktop_entry" >&2
    exit 1
}
test -f "$extracted_archive/$desktop_entry" || {
    printf '%s\n' "release archive desktop entry is not a regular file: $desktop_entry" >&2
    exit 1
}
test "$(stat -c '%a' "$extracted_archive/$desktop_entry")" = 644 || {
    printf '%s\n' "release archive desktop entry has unexpected permissions: $desktop_entry" >&2
    exit 1
}
report_helper="wayexpand-test-linux-$release_arch/libexec/wayexpand-certification/kwin-e2e-report.sh"
grep -Fxq "$report_helper" "$archive_listing" || {
    printf '%s\n' "release archive is missing $report_helper" >&2
    exit 1
}
test -f "$extracted_archive/$report_helper"
# Run the packaged harness far enough to resolve its adjacent sourced helper.
# An isolated PATH forces the predictable missing-compositor error without
# starting a desktop session or depending on the host's installed KWin tools.
probe_bin="$test_root/harness-probe-bin"
mkdir -m 0700 "$probe_bin"
ln -s "$(command -v bash)" "$probe_bin/bash"
ln -s "$(command -v dirname)" "$probe_bin/dirname"
if PATH="$probe_bin" "$extracted_archive/wayexpand-test-linux-$release_arch/libexec/wayexpand-certification/test-kwin-e2e.sh" \
    --source=stdin >"$test_root/harness-probe.out" 2>&1; then
    printf '%s\n' 'packaged KWin harness unexpectedly ran without compositor tools' >&2
    exit 1
fi
grep -F 'error: kwin_wayland is required' "$test_root/harness-probe.out" >/dev/null
test "$(stat -c '%a' "$extracted_archive/wayexpand-test-linux-$release_arch/expansions.toml")" = 600
packaged_cli="$extracted_archive/wayexpand-test-linux-$release_arch/bin/wayexpand"
"$packaged_cli" --version | grep -F 'wayexpand ' >/dev/null
"$packaged_cli" help doctor | grep -F 'doctor --certify' >/dev/null
if grep -E '(^|/)\.git(/|$)|(^|/)docs/archive(/|$)' "$archive_listing" >/dev/null; then
    printf '%s\n' 'release archive contains excluded repository content' >&2
    exit 1
fi

bin_dir="$test_root/home/.local/bin"
config_dir="$test_root/home/.config/wayexpand"
runtime_dir="$test_root/runtime"
mkdir -p "$bin_dir" "$config_dir" "$runtime_dir"
# mkdir honors the umask, and a default of 002 (Debian/Ubuntu
# user-private-group setups) leaves these group-writable at 0775, which the
# configuration directory trust check correctly refuses to load from. Assert
# the mode the fixture means instead of inheriting the developer's shell.
chmod -R go-w "$test_root"
install -m 0755 "$target_dir/release/wayexpand" "$bin_dir/"
install -m 0755 "$target_dir/release/wayexpand-daemon" "$bin_dir/"
install -m 0755 "$target_dir/release/wayexpand-ui" "$bin_dir/"
install -m 0755 "$target_dir/release/wayexpand-gui" "$bin_dir/"
install -m 0600 "$project_dir/expansions.toml" "$config_dir/expansions.toml"

export HOME="$test_root/home"
export PATH="$bin_dir:/usr/bin:/bin"
config_path="$config_dir/expansions.toml"

wayexpand validate "$config_path" >/dev/null
wayexpand test ';;hello' "$config_path" | grep -Fx 'Hello from Wayland!'
wayexpand test-hotkey Ctrl+Alt+M --json "$config_path" | grep -F '"matched":false'
doctor_json=$(env -u XDG_RUNTIME_DIR wayexpand doctor --json "$config_path" 2>/dev/null || true)
if ! printf '%s' "$doctor_json" | grep -F "\"config\":{\"error\":null,\"path\":\"$config_path\",\"valid\":true}" >/dev/null; then
    printf '%s\n' 'doctor JSON did not report the fixture configuration as valid:' >&2
    printf '%s\n' "$doctor_json" >&2
    exit 1
fi
if ! printf '%s' "$doctor_json" | grep -F '"policy":{"exists":' >/dev/null; then
    printf '%s\n' 'doctor JSON omitted organization-policy presence:' >&2
    printf '%s\n' "$doctor_json" >&2
    exit 1
fi

[ "$(stat -c '%a' "$config_path")" = 600 ]

# A staged package must also work when it does not ship an example into the
# user's home. `setup` is the explicit first-run initializer and must create a
# private config before attempting to start the selected user service.
fresh_root=$(mktemp -d "$test_root/fresh-first-run.XXXXXX")
fresh_home="$fresh_root/home"
fresh_config_home="$fresh_root/config"
fresh_bin="$fresh_root/bin"
fresh_systemctl_log="$fresh_root/systemctl.log"
mkdir -p "$fresh_home" "$fresh_config_home" "$fresh_bin"
chmod 0700 "$fresh_home" "$fresh_config_home"
# This systemctl starts nothing: no WayExpand unit is installed yet, as on a
# fresh system, and the unit reports itself failed once started, as one whose
# daemon exits during startup does.
cat >"$fresh_bin/systemctl" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"${WAYEXPAND_TEST_SYSTEMCTL_LOG:?}"
case "${2:-}" in
    is-failed) printf '%s\n' failed ;;
    show) printf '%s\n' LoadState=not-found UnitFileState= ActiveState=inactive ;;
esac
exit 0
EOF
chmod 0755 "$fresh_bin/systemctl"
install -m 0755 "$target_dir/release/wayexpand" "$fresh_bin/wayexpand"
install -m 0755 "$target_dir/release/wayexpand-daemon" "$fresh_bin/wayexpand-daemon"
: >"$fresh_systemctl_log"
# A started unit is not a ready route: setup must say the service failed
# instead of reporting success.
if HOME="$fresh_home" \
    XDG_CONFIG_HOME="$fresh_config_home" \
    WAYEXPAND_TEST_SYSTEMCTL_LOG="$fresh_systemctl_log" \
    PATH="$fresh_bin:/usr/bin:/bin" \
    wayexpand setup --backend=input-method --yes >"$fresh_root/setup.out" 2>&1; then
    printf '%s\n' 'setup reported success although the service never became ready' >&2
    exit 1
fi
grep -F 'WX-SETUP-SERVICE-001' "$fresh_root/setup.out" >/dev/null || {
    printf '%s\n' 'fresh setup did not identify the expected service-readiness failure:' >&2
    cat "$fresh_root/setup.out" >&2
    exit 1
}
grep -F 'SETUP RESULT: ACTION REQUIRED' "$fresh_root/setup.out" >/dev/null || {
    printf '%s\n' 'fresh setup did not report its incomplete route as action required:' >&2
    cat "$fresh_root/setup.out" >&2
    exit 1
}
fresh_config="$fresh_config_home/wayexpand/expansions.toml"
[ -f "$fresh_config" ] || {
    printf 'first-run setup did not create its configuration at %s\n' "$fresh_config" >&2
    cat "$fresh_root/setup.out" >&2
    exit 1
}
[ "$(stat -c '%a' "$fresh_config")" = 600 ] || {
    printf '%s\n' 'first-run setup did not create a private configuration file' >&2
    stat -c '%a %n' "$fresh_config" >&2
    exit 1
}
HOME="$fresh_home" \
XDG_CONFIG_HOME="$fresh_config_home" \
PATH="$fresh_bin:/usr/bin:/bin" \
    wayexpand validate >/dev/null
grep -F -- '--user enable wayexpand-input-method.service' "$fresh_systemctl_log" >/dev/null || {
    printf '%s\n' 'setup did not enable the requested input-method service:' >&2
    cat "$fresh_systemctl_log" >&2
    exit 1
}
grep -F -- '--user restart wayexpand-input-method.service' "$fresh_systemctl_log" >/dev/null || {
    printf '%s\n' 'setup did not restart the requested input-method service:' >&2
    cat "$fresh_systemctl_log" >&2
    exit 1
}
# The route was not installed before setup, so the failed attempt must not
# stay enabled for the next login.
grep -F -- '--user disable wayexpand-input-method.service' "$fresh_systemctl_log" >/dev/null || {
    printf '%s\n' 'failed setup did not disable the route it had just enabled:' >&2
    cat "$fresh_systemctl_log" >&2
    exit 1
}

# Rollback restores the systemd user environment exactly, including a value
# `systemctl show-environment` would print escaped. The manager is read over
# D-Bus (stubbed busctl); the restore imports the original value through the
# child environment, which the stub records.
cat >"$fresh_bin/busctl" <<'EOF'
#!/bin/sh
printf '%s\n' '{"type":"as","data":["WAYLAND_DISPLAY=old \"display\" \\ ünï"]}'
EOF
cat >"$fresh_bin/loginctl" <<'EOF'
#!/bin/sh
exit 0
EOF
cat >"$fresh_bin/systemctl" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"${WAYEXPAND_TEST_SYSTEMCTL_LOG:?}"
case "$*" in
    "--user import-environment WAYLAND_DISPLAY")
        printf 'restored=%s\n' "$WAYLAND_DISPLAY" >>"$WAYEXPAND_TEST_SYSTEMCTL_LOG" ;;
esac
case "${2:-}" in
    is-failed) printf '%s\n' failed ;;
    show) printf '%s\n' LoadState=not-found UnitFileState= ActiveState=inactive ;;
esac
exit 0
EOF
chmod 0755 "$fresh_bin/busctl" "$fresh_bin/loginctl" "$fresh_bin/systemctl"
: >"$fresh_systemctl_log"
fresh_state="$fresh_home/.local/state/wayexpand"
# Model a real graphical login so rollback can distinguish this failed switch
# from recovery after a later login. Without a session ID or Wayland socket,
# recovery correctly treats the environment as belonging to an unknown session
# and refuses to publish the previous display back into the shared manager.
if env -u DISPLAY HOME="$fresh_home" \
    USER=release-test \
    XDG_CONFIG_HOME="$fresh_config_home" \
    XDG_SESSION_ID=release-test-session \
    XDG_SESSION_TYPE=wayland \
    WAYLAND_DISPLAY=wayland-new \
    WAYEXPAND_TEST_SYSTEMCTL_LOG="$fresh_systemctl_log" \
    PATH="$fresh_bin:/usr/bin:/bin" \
    wayexpand setup --backend=input-method --yes >"$fresh_root/rollback.out" 2>&1; then
    printf '%s\n' 'setup reported success although the service never became ready' >&2
    exit 1
fi
grep -Fx 'WAYEXPAND_SETUP_ROLLBACK=restored' "$fresh_root/rollback.out" >/dev/null || {
    printf '%s\n' 'setup did not report successful rollback:' >&2
    cat "$fresh_root/rollback.out" >&2
    exit 1
}
grep -Fx 'restored=old "display" \ ünï' "$fresh_systemctl_log" >/dev/null || {
    printf '%s\n' 'rollback did not restore the original systemd session environment:' >&2
    cat "$fresh_systemctl_log" >&2
    exit 1
}
[ ! -e "$fresh_state/setup-route-transaction.json" ] || {
    printf '%s\n' 'successful rollback left a setup transaction journal behind' >&2
    ls -l "$fresh_state/setup-route-transaction.json" >&2
    exit 1
}
HOME="$fresh_home" PATH="$fresh_bin:/usr/bin:/bin" wayexpand setup --recover |
    grep -Fx 'No interrupted setup run needs undoing.' >/dev/null

# Login recovery must also start a route that is still enabled but inactive,
# even when the shared manager already has this session's environment. This is
# the common standalone-compositor case where graphical-session.target did not
# activate the unit.
recovery_bin="$fresh_root/recovery-bin"
recovery_log="$fresh_root/recovery-systemctl.log"
mkdir -m 0700 "$recovery_bin"
cat >"$recovery_bin/systemctl" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"${WAYEXPAND_TEST_SYSTEMCTL_LOG:?}"
case "${2:-}" in
    show-environment)
        printf 'WAYLAND_DISPLAY=%s\n' "${WAYLAND_DISPLAY:?}"
        ;;
    show)
        unit=${3:-}
        if [ "$unit" = wayexpand-input-method.service ]; then
            printf 'Id=%s\nLoadState=loaded\nUnitFileState=enabled\nActiveState=inactive\n' "$unit"
        else
            printf 'Id=%s\nLoadState=not-found\nUnitFileState=\nActiveState=inactive\n' "$unit"
        fi
        ;;
esac
exit 0
EOF
cat >"$recovery_bin/loginctl" <<'EOF'
#!/bin/sh
case "${1:-}" in
    list-sessions) printf '1 1000 %s seat0 tty2\n' "${USER:?}" ;;
    show-session) printf 'wayland\n' ;;
esac
EOF
chmod 0755 "$recovery_bin/systemctl" "$recovery_bin/loginctl"
: >"$recovery_log"
env -i \
    HOME="$fresh_home" \
    XDG_CONFIG_HOME="$fresh_config_home" \
    XDG_RUNTIME_DIR="$runtime_dir" \
    DBUS_SESSION_BUS_ADDRESS="unix:path=$runtime_dir/bus" \
    WAYLAND_DISPLAY=wayland-0 \
    USER="$(id -un)" \
    WAYEXPAND_TEST_SYSTEMCTL_LOG="$recovery_log" \
    PATH="$recovery_bin:/usr/bin:/bin" \
        "$fresh_bin/wayexpand" setup --sync-session >"$fresh_root/login-recovery.out" 2>&1
grep -F -- '--user start wayexpand-input-method.service' "$recovery_log" >/dev/null || {
    printf '%s\n' 'login recovery did not start the enabled, inactive input-method route:' >&2
    cat "$recovery_log" >&2
    cat "$fresh_root/login-recovery.out" >&2
    exit 1
}
grep -F 'Started wayexpand-input-method.service, the selected route for this graphical login.' \
    "$fresh_root/login-recovery.out" >/dev/null || {
    printf '%s\n' 'login recovery did not report the selected route start:' >&2
    cat "$fresh_root/login-recovery.out" >&2
    exit 1
}

printf '%s\n' "release smoke test passed"
