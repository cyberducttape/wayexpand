#!/bin/sh
set -eu

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
if [ -x "${WAYEXPAND_CLI:-$project_dir/target/debug/wayexpand}" ]; then
    install_check_cli=${WAYEXPAND_CLI:-$project_dir/target/debug/wayexpand}
elif [ -x "$project_dir/target/release/wayexpand" ]; then
    install_check_cli="$project_dir/target/release/wayexpand"
else
    printf '%s\n' 'error: build wayexpand before running the release installer check' >&2
    exit 1
fi
test_root=$(mktemp -d "${TMPDIR:-/tmp}/wayexpand-release-test.XXXXXX")
trap 'rm -rf "$test_root"' EXIT INT TERM
# Never reach the invoking user's real systemd manager or session bus, even
# where a test leaves systemctl unstubbed: any real `systemctl --user` then
# fails instead of stopping or disabling the developer's own services.
isolated_runtime="$test_root/runtime"
mkdir -m 0700 "$isolated_runtime"
export XDG_RUNTIME_DIR="$isolated_runtime"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$isolated_runtime/bus"

release_dir="$test_root/wayexpand-0.0.0-linux-x86_64"
mkdir -p "$release_dir/bin" "$release_dir/systemd" "$release_dir/desktop" "$release_dir/docs" "$release_dir/scripts" "$release_dir/udev" "$release_dir/ibus/component" "$release_dir/icons" "$release_dir/libexec/wayexpand-certification/bin"
for binary in wayexpand-daemon wayexpand-action-broker wayexpand-ui wayexpand-gui wayexpand-ibus; do
    printf '#!/bin/sh\nexit 0\n' >"$release_dir/bin/$binary"
    chmod 0755 "$release_dir/bin/$binary"
done
cat >"$release_dir/bin/wayexpand" <<'EOF'
#!/bin/sh
if [ "$#" -eq 2 ] && [ "$1" = upgrade ] && [ "$2" = --check ]; then
    printf '%s\n' 'Daemon: old-test-build'
    case "${UPGRADE_REPORT:-daemon}" in
        daemon)
            printf '%s\n' 'Action: restart the affected service after validating the new payload'
            printf '%s\n' 'Process to restart: /test/wayexpand-daemon (PID 4242)'
            printf '%s\n' 'Service: wayexpand-evdev.service (systemd --user)'
            ;;
        broker)
            printf '%s\n' 'Action: restart the active Action Broker service to load its updated binary'
            printf '%s\n' 'Action Broker process to restart: /test/wayexpand-action-broker (PID 4343)'
            printf '%s\n' 'Service: wayexpand-action-broker.service (systemd --user)'
            ;;
        none)
            printf '%s\n' 'Action: no runtime version mismatch detected'
            ;;
    esac
fi
exit 0
EOF
chmod 0755 "$release_dir/bin/wayexpand"
for helper in wx-e2e-sink wx-e2e-type wx-e2e-eis-relay; do
    printf '#!/bin/sh\nexit 0\n' >"$release_dir/libexec/wayexpand-certification/bin/$helper"
    chmod 0755 "$release_dir/libexec/wayexpand-certification/bin/$helper"
done
install -m 0755 "$project_dir/scripts/test-kwin-e2e.sh" \
    "$project_dir/scripts/kwin-e2e-session.sh" \
    "$release_dir/libexec/wayexpand-certification/"
install -m 0644 "$project_dir/scripts/e2e-lib.sh" \
    "$project_dir/scripts/kwin-e2e-report.sh" \
    "$release_dir/libexec/wayexpand-certification/"
install -m 0644 "$project_dir/systemd/wayexpand-input-method.service" "$release_dir/systemd/"
install -m 0644 "$project_dir/systemd/wayexpand-evdev.service" "$release_dir/systemd/"
install -m 0644 "$project_dir/systemd/wayexpand-control.service" "$release_dir/systemd/"
install -m 0644 "$project_dir/systemd/wayexpand-action-broker.service" "$release_dir/systemd/"
install -m 0644 "$project_dir/desktop/wayexpand.desktop" "$release_dir/desktop/"
cp -a "$project_dir/assets/icon/hicolor" "$release_dir/icons/"
install -m 0644 "$project_dir/installer-components.toml" "$release_dir/installer-components.toml"
install -m 0644 "$project_dir/desktop/wayexpand-ibus.xml" "$release_dir/ibus/component/"
install -m 0644 "$project_dir/expansions.toml" "$release_dir/expansions.toml"
install -m 0600 "$project_dir/broker.toml.example" "$release_dir/broker.toml.example"
install -m 0755 "$project_dir/scripts/install-release.sh" "$release_dir/scripts/"
install -m 0644 "$project_dir/scripts/desktop-compatibility.sh" "$release_dir/scripts/"
install -m 0755 "$project_dir/scripts/install-xdg-systemd-dropins.sh" "$release_dir/scripts/"
install -m 0755 "$project_dir/scripts/write-user-desktop-entry.sh" "$release_dir/scripts/"
install -m 0755 "$project_dir/scripts/hash-install-payload.sh" "$release_dir/scripts/"
install -m 0755 "$project_dir/scripts/uninstall-user.sh" "$release_dir/scripts/"
install -m 0755 "$project_dir/scripts/install-evdev-permissions.sh" "$release_dir/scripts/"
install -m 0644 "$project_dir/udev/71-wayexpand-evdev.rules" "$release_dir/udev/"
install -m 0644 "$project_dir/udev/69-wayexpand-evdev-uaccess.rules" "$release_dir/udev/"

# install-evdev-permissions.sh must work from this release layout too (it
# looks for udev/71-wayexpand-evdev.rules next to its own scripts/ dir).
"$release_dir/scripts/install-evdev-permissions.sh" --dry-run >/dev/null

mkdir -p "$test_root/home" "$test_root/config"
chmod 0700 "$test_root/config"
export XDG_DATA_HOME="$test_root/custom-data"
install -m 0644 "$project_dir/io.github.cyberducttape.WayExpand.metainfo.xml" \
    "$release_dir/io.github.cyberducttape.WayExpand.metainfo.xml"
install -m 0644 "$project_dir/docs/wayexpand.1" "$release_dir/docs/wayexpand.1"

if HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/config" \
    "$release_dir/scripts/install-release.sh" --enable >/dev/null 2>&1; then
    printf '%s\n' 'release installer accepted --enable without --service' >&2
    exit 1
fi
[ ! -e "$test_root/home/.local" ]

# Existing directories at file destinations must be rejected before the active
# version is switched. Cover executable, service, and desktop destinations.
for collision in bin service dropin desktop; do
    collision_home="$test_root/collision-$collision"
    collision_config="$test_root/collision-config-$collision"
    collision_data="$test_root/collision-data-$collision"
    case "$collision" in
        bin) collision_target="$collision_home/.local/bin/wayexpand" ;;
        service) collision_target="$collision_config/systemd/user/wayexpand-input-method.service" ;;
        dropin) collision_target="$collision_config/systemd/user/wayexpand-input-method.service.d/10-xdg-paths.conf" ;;
        desktop) collision_target="$collision_data/applications/wayexpand.desktop" ;;
    esac
    mkdir -p "$(dirname "$collision_target")"
    mkdir "$collision_target"
    if HOME="$collision_home" XDG_CONFIG_HOME="$collision_config" XDG_DATA_HOME="$collision_data" \
        "$release_dir/scripts/install-release.sh" >"$test_root/collision-$collision.log" 2>&1; then
        printf '%s\n' "release installer accepted a directory at its $collision destination" >&2
        exit 1
    fi
    grep -F "installation target is a directory: $collision_target" "$test_root/collision-$collision.log" >/dev/null
    [ ! -e "$collision_home/.local/lib/wayexpand/current" ]
done

# Stub out systemctl so this test never touches the invoking user's real
# systemd session, no matter what HOME/XDG_CONFIG_HOME are set to (systemctl
# talks to the session bus, which is independent of those variables).
stub_bin="$test_root/stub-bin"
mkdir -p "$stub_bin"
cat >"$stub_bin/systemctl" <<'EOF'
#!/bin/sh
if [ -n "${SYSTEMCTL_LOG:-}" ]; then
    printf '%s\n' "$*" >>"$SYSTEMCTL_LOG"
fi
case "$*" in
    "--user is-active --quiet "*) exit 0 ;;
    "--user is-enabled "*|"--user is-active "*) exit 1 ;;
esac
exit 0
EOF
chmod 0755 "$stub_bin/systemctl"
systemctl_log="$test_root/systemctl.log"
: >"$systemctl_log"

# Inject a failure after each group of non-versioned installation writes.
# Fresh installs must leave no active pointer or partially installed files.
for failure_stage in binaries services dropins desktop metadata icons configuration broker_configuration; do
    failure_home="$test_root/failure-$failure_stage-home"
    failure_config="$test_root/failure-$failure_stage-config"
    failure_data="$test_root/failure-$failure_stage-data"
    failure_state="$test_root/failure-$failure_stage-state"
    if PATH="$stub_bin:$PATH" WAYEXPAND_INSTALL_TEST_FAIL_AFTER="$failure_stage" \
        HOME="$failure_home" XDG_CONFIG_HOME="$failure_config" XDG_DATA_HOME="$failure_data" \
        XDG_STATE_HOME="$failure_state" \
        "$release_dir/scripts/install-release.sh" >"$test_root/failure-$failure_stage.out" 2>&1; then
        printf '%s\n' "installer ignored injected failure after $failure_stage" >&2
        exit 1
    fi
    [ ! -e "$failure_home/.local/lib/wayexpand/current" ]
    [ ! -e "$failure_home/.local/bin/wayexpand" ]
    [ ! -e "$failure_config/systemd/user/wayexpand-input-method.service" ]
    [ ! -e "$failure_config/systemd/user/wayexpand-input-method.service.d/10-xdg-paths.conf" ]
    [ ! -e "$failure_data/applications/wayexpand.desktop" ]
    [ ! -e "$failure_data/metainfo/io.github.cyberducttape.WayExpand.metainfo.xml" ]
    [ ! -e "$failure_data/man/man1/wayexpand.1" ]
    [ ! -e "$failure_data/icons/hicolor/16x16/apps/wayexpand.png" ]
    [ ! -e "$failure_config/wayexpand/expansions.toml" ]
    [ ! -e "$failure_config/wayexpand/broker.toml" ]
    [ ! -e "$failure_data/ibus/component/wayexpand.xml" ]
    [ ! -e "$failure_state/wayexpand/previous-install" ]
    if [ -d "$failure_state/wayexpand" ] &&
        find "$failure_state/wayexpand" -maxdepth 1 -name '.install-rollback-*' -print | grep . >/dev/null; then
        printf '%s\n' "installer left rollback snapshots after recovery from $failure_stage" >&2
        exit 1
    fi
done

# An interrupted upgrade restores pre-existing contents, symlinks, and
# configuration while returning the active pointer to its previous payload.
rollback_home="$test_root/rollback-home"
rollback_config="$test_root/rollback-config"
rollback_data="$test_root/rollback-data"
rollback_state="$test_root/rollback-state"
PATH="$stub_bin:$PATH" HOME="$rollback_home" XDG_CONFIG_HOME="$rollback_config" \
    XDG_DATA_HOME="$rollback_data" XDG_STATE_HOME="$rollback_state" \
    "$release_dir/scripts/install-release.sh" >/dev/null 2>&1
rollback_version=$(readlink "$rollback_home/.local/lib/wayexpand/current")
printf '%s\n' 'preserved metadata' >"$rollback_data/metainfo/io.github.cyberducttape.WayExpand.metainfo.xml"
printf '%s\n' 'preserved manual' >"$rollback_data/man/man1/wayexpand.1"
printf '%s\n' 'preserved icon' >"$rollback_data/icons/hicolor/16x16/apps/wayexpand.png"
printf '%s\n' 'preserved drop-in' >"$rollback_config/systemd/user/wayexpand-input-method.service.d/10-xdg-paths.conf"
printf '%s\n' 'preserved configuration' >"$rollback_config/wayexpand/expansions.toml"
printf '%s\n' 'preserved broker policy' >"$rollback_config/wayexpand/broker.toml"
desktop_link=$(readlink "$rollback_data/applications/wayexpand.desktop")
service_link=$(readlink "$rollback_config/systemd/user/wayexpand-input-method.service")
upgrade_release="$test_root/wayexpand-0.0.9-linux-x86_64"
cp -R "$release_dir" "$upgrade_release"
printf '%s\n' 'attempted upgrade metadata' >"$upgrade_release/io.github.cyberducttape.WayExpand.metainfo.xml"
printf '%s\n' 'attempted upgrade manual' >"$upgrade_release/docs/wayexpand.1"
printf '%s\n' 'attempted upgrade icon' >"$upgrade_release/icons/hicolor/16x16/apps/wayexpand.png"
if PATH="$stub_bin:$PATH" WAYEXPAND_INSTALL_TEST_FAIL_AFTER=broker_configuration \
    HOME="$rollback_home" XDG_CONFIG_HOME="$rollback_config" XDG_DATA_HOME="$rollback_data" \
    XDG_STATE_HOME="$rollback_state" "$upgrade_release/scripts/install-release.sh" \
    >"$test_root/rollback-upgrade.out" 2>&1; then
    printf '%s\n' 'installer ignored injected upgrade failure' >&2
    exit 1
fi
[ "$(readlink "$rollback_home/.local/lib/wayexpand/current")" = "$rollback_version" ]
[ "$(readlink "$rollback_data/applications/wayexpand.desktop")" = "$desktop_link" ]
[ "$(readlink "$rollback_config/systemd/user/wayexpand-input-method.service")" = "$service_link" ]
grep -Fx 'preserved metadata' "$rollback_data/metainfo/io.github.cyberducttape.WayExpand.metainfo.xml" >/dev/null
grep -Fx 'preserved manual' "$rollback_data/man/man1/wayexpand.1" >/dev/null
grep -Fx 'preserved icon' "$rollback_data/icons/hicolor/16x16/apps/wayexpand.png" >/dev/null
grep -Fx 'preserved drop-in' "$rollback_config/systemd/user/wayexpand-input-method.service.d/10-xdg-paths.conf" >/dev/null
grep -Fx 'preserved configuration' "$rollback_config/wayexpand/expansions.toml" >/dev/null
grep -Fx 'preserved broker policy' "$rollback_config/wayexpand/broker.toml" >/dev/null
[ ! -e "$rollback_state/wayexpand/previous-install" ]

# Keep the normal uninstall assertion hermetic too.  The uninstaller checks
# the host process table when the user systemd bus is unavailable; without a
# stub here, an unrelated WayExpand daemon running for the developer would
# make this temporary-install test fail before it reaches its explicit
# active-process safety case below.
cat >"$stub_bin/ps" <<'EOF'
#!/bin/sh
exit 0
EOF
chmod 0755 "$stub_bin/ps"

PATH="$stub_bin:$PATH" \
HOME="$test_root/home" \
XDG_CONFIG_HOME="$test_root/config" \
"$release_dir/scripts/install-release.sh" >"$test_root/release-install.out" 2>&1

grep -F 'Process to restart: /test/wayexpand-daemon (PID 4242)' \
    "$test_root/release-install.out" >/dev/null
grep -F 'Service: wayexpand-evdev.service (systemd --user)' \
    "$test_root/release-install.out" >/dev/null
grep -F '/wayexpand" upgrade --apply' "$test_root/release-install.out" >/dev/null

PATH="$stub_bin:$PATH" UPGRADE_REPORT=broker \
HOME="$test_root/broker-home" XDG_CONFIG_HOME="$test_root/broker-config" \
"$release_dir/scripts/install-release.sh" >"$test_root/broker-install.out" 2>&1
grep -F 'Action Broker process to restart: /test/wayexpand-action-broker (PID 4343)' \
    "$test_root/broker-install.out" >/dev/null
grep -F 'Service: wayexpand-action-broker.service (systemd --user)' \
    "$test_root/broker-install.out" >/dev/null
grep -F '/wayexpand" upgrade --apply' "$test_root/broker-install.out" >/dev/null

PATH="$stub_bin:$PATH" UPGRADE_REPORT=none \
HOME="$test_root/no-upgrade-home" XDG_CONFIG_HOME="$test_root/no-upgrade-config" \
"$release_dir/scripts/install-release.sh" >"$test_root/no-upgrade-install.out" 2>&1
if grep -F '/wayexpand" upgrade --apply' "$test_root/no-upgrade-install.out" >/dev/null; then
    printf '%s\n' 'release installer recommended an upgrade without a runtime mismatch' >&2
    exit 1
fi

[ -x "$test_root/home/.local/bin/wayexpand" ]
[ -x "$test_root/home/.local/bin/wayexpand-daemon" ]
[ -x "$test_root/home/.local/bin/wayexpand-action-broker" ]
[ -x "$test_root/home/.local/bin/wayexpand-ui" ]
[ -x "$test_root/home/.local/bin/wayexpand-gui" ]
[ -x "$test_root/home/.local/bin/wayexpand-ibus" ]
[ -L "$test_root/home/.local/lib/wayexpand/current" ]
[ -x "$test_root/home/.local/lib/wayexpand/current/bin/wayexpand-daemon" ]
[ -x "$test_root/home/.local/lib/wayexpand/current/libexec/wayexpand-certification/bin/wx-e2e-sink" ]
[ -f "$test_root/home/.local/lib/wayexpand/current/libexec/wayexpand-certification/kwin-e2e-report.sh" ]
# Install directories are named by version and payload content.
first_version=$(readlink "$test_root/home/.local/lib/wayexpand/current")
case "$first_version" in
    0.0.0-*) [ "${#first_version}" -eq $((6 + 64)) ] ;;
    *) printf '%s\n' "unexpected install directory: $first_version" >&2; exit 1 ;;
esac
# IBus never reads per-user component directories; setup installs it.
[ ! -e "$test_root/custom-data/ibus/component/wayexpand.xml" ]
[ -f "$test_root/home/.local/lib/wayexpand/current/ibus/wayexpand.xml" ]
[ -f "$test_root/home/.local/lib/wayexpand/current/share/wayexpand/installer-components.toml" ]
[ -f "$test_root/home/.local/lib/wayexpand/current/expansions.toml" ]
[ -f "$test_root/config/wayexpand/expansions.toml" ]
[ "$(stat -c '%a' "$test_root/config/wayexpand")" = 700 ]
[ -L "$test_root/custom-data/applications/wayexpand.desktop" ]
# The launcher and its picker action must start the installed GUI even when
# the graphical session's PATH lacks ~/.local/bin.
env PATH=/usr/bin:/bin "$project_dir/scripts/check-desktop-launcher.sh" "$test_root/custom-data/applications/wayexpand.desktop"
if [ ! -e /usr/bin/wayexpand-gui ] && env PATH=/usr/bin:/bin \
    "$project_dir/scripts/check-desktop-launcher.sh" "$project_dir/desktop/wayexpand.desktop" 2>/dev/null; then
    printf '%s\n' 'error: the launcher check accepted a bare wayexpand-gui without it on PATH' >&2
    exit 1
fi
[ -f "$test_root/custom-data/metainfo/io.github.cyberducttape.WayExpand.metainfo.xml" ]
[ -f "$test_root/custom-data/man/man1/wayexpand.1" ]
[ -f "$test_root/config/systemd/user/wayexpand-input-method.service" ]
[ -f "$test_root/config/systemd/user/wayexpand-evdev.service" ]
# IBus setup enables the control-only unit, so every install ships it.
[ -f "$test_root/config/systemd/user/wayexpand-control.service" ]
grep -Fx 'ExecStart=%h/.local/lib/wayexpand/current/bin/wayexpand-daemon --source=control --backend=libei' \
    "$test_root/config/systemd/user/wayexpand-control.service" >/dev/null
[ -f "$test_root/config/systemd/user/wayexpand-action-broker.service" ]
[ -f "$test_root/config/systemd/user/wayexpand-input-method.service.d/10-xdg-paths.conf" ]
[ -f "$test_root/config/systemd/user/wayexpand-evdev.service.d/10-xdg-paths.conf" ]
[ -f "$test_root/config/systemd/user/wayexpand-action-broker.service.d/10-xdg-paths.conf" ]
[ -d "$test_root/home/.local/state/wayexpand" ]
[ "$(stat -c '%a' "$test_root/home/.local/state/wayexpand")" = 700 ]
[ ! -e "$test_root/config/systemd/user/wayexpand.service" ]
[ -f "$test_root/config/wayexpand/expansions.toml" ]
[ -f "$test_root/config/wayexpand/broker.toml" ]
release_install_report=$(HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/config" \
    XDG_DATA_HOME="$test_root/custom-data" PATH="$test_root/home/.local/bin:$PATH" \
    "$install_check_cli" install-check --json 2>/dev/null || true)
printf '%s\n' "$release_install_report" | python3 -c '
import json, sys
report = json.load(sys.stdin)
checks = {check["component"]: check for check in report["checks"]}
assert report["ready"] is True, checks
for component in ("ibus", "ibus_engine_executable", "installer_contract",
                  "default_config_template", "active_configuration", "xdg_config_home",
                  "xdg_data_home"):
    assert checks[component]["status"] == "pass", (component, checks.get(component))
'

# Enabling evdev without its consent marker would leave an inert unit that
# systemd reports as started.
if PATH="$stub_bin:$PATH" SYSTEMCTL_LOG="$systemctl_log" HOME="$test_root/home" \
    XDG_CONFIG_HOME="$test_root/config" \
    "$release_dir/scripts/install-release.sh" --enable --service=wayexpand-evdev.service \
    >"$test_root/evdev-no-consent.out" 2>&1; then
    printf '%s\n' 'installer enabled evdev without the consent marker' >&2
    exit 1
fi
# The marker lives at the unit's fixed $HOME/.config path even with a custom
# XDG_CONFIG_HOME, because systemd checks the condition before any XDG
# environment applies.
grep -F "$test_root/home/.config/wayexpand/evdev-sensitive-fields-ack" \
    "$test_root/evdev-no-consent.out" >/dev/null
# A marker at the old XDG location is not consent the service can see; the
# installer refuses and says where to move it.
install -d -m 0700 "$test_root/config/wayexpand"
install -m 0600 /dev/null "$test_root/config/wayexpand/evdev-sensitive-fields-ack"
if PATH="$stub_bin:$PATH" SYSTEMCTL_LOG="$systemctl_log" HOME="$test_root/home" \
    XDG_CONFIG_HOME="$test_root/config" \
    "$release_dir/scripts/install-release.sh" --enable --service=wayexpand-evdev.service \
    >"$test_root/evdev-legacy-consent.out" 2>&1; then
    printf '%s\n' 'installer accepted a consent marker the evdev unit cannot see' >&2
    exit 1
fi
grep -F "mv $test_root/config/wayexpand/evdev-sensitive-fields-ack $test_root/home/.config/wayexpand/evdev-sensitive-fields-ack" \
    "$test_root/evdev-legacy-consent.out" >/dev/null
install -d -m 0700 "$test_root/home/.config/wayexpand"
mv "$test_root/config/wayexpand/evdev-sensitive-fields-ack" \
    "$test_root/home/.config/wayexpand/evdev-sensitive-fields-ack"

PATH="$stub_bin:$PATH" \
SYSTEMCTL_LOG="$systemctl_log" \
HOME="$test_root/home" \
XDG_CONFIG_HOME="$test_root/config" \
"$release_dir/scripts/install-release.sh" \
    --enable --service=wayexpand-evdev.service
grep -F -- '--user daemon-reload' "$systemctl_log" >/dev/null
grep -F -- '--user enable wayexpand-evdev.service' "$systemctl_log" >/dev/null
grep -F -- '--user restart wayexpand-evdev.service' "$systemctl_log" >/dev/null
[ "$(cat "$test_root/home/.local/state/wayexpand/previous-install")" = "$first_version" ]

# A new release whose service fails to start must atomically restore the
# previously active version.
next_release="$test_root/wayexpand-0.0.1-linux-x86_64"
cp -R "$release_dir" "$next_release"
cat >"$stub_bin/systemctl" <<'EOF'
#!/bin/sh
case "$*" in
    "--user restart "*) exit 1 ;;
    "--user is-active --quiet "*) exit 0 ;;
    *) exit 0 ;;
esac
EOF
chmod 0755 "$stub_bin/systemctl"
if PATH="$stub_bin:$PATH" HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/config" \
    "$next_release/scripts/install-release.sh" --enable --service=wayexpand-evdev.service \
    >/dev/null 2>&1; then
    printf '%s\n' 'installer accepted a service startup failure' >&2
    exit 1
fi
[ "$(readlink "$test_root/home/.local/lib/wayexpand/current")" = "$first_version" ]

enable_failure_release="$test_root/wayexpand-0.0.2-linux-x86_64"
cp -R "$release_dir" "$enable_failure_release"
cat >"$stub_bin/systemctl" <<'EOF'
#!/bin/sh
case "$*" in
    "--user enable "*) exit 1 ;;
    *) exit 0 ;;
esac
EOF
chmod 0755 "$stub_bin/systemctl"
if PATH="$stub_bin:$PATH" HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/config" \
    "$enable_failure_release/scripts/install-release.sh" --enable --service=wayexpand-evdev.service \
    >/dev/null 2>&1; then
    printf '%s\n' 'installer accepted a systemctl enable failure' >&2
    exit 1
fi
[ "$(readlink "$test_root/home/.local/lib/wayexpand/current")" = "$first_version" ]

# A corrected archive with the same version string must not reuse the
# binaries installed from the earlier one.
corrected_release="$test_root/corrected/wayexpand-0.0.0-linux-x86_64"
mkdir -p "$test_root/corrected"
cp -R "$release_dir" "$corrected_release"
printf '#!/bin/sh\necho corrected\n' >"$corrected_release/bin/wayexpand-daemon"
printf '#!/bin/sh\nexit 0\n' >"$stub_bin/systemctl"
chmod 0755 "$stub_bin/systemctl"
PATH="$stub_bin:$PATH" HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/config" \
    "$corrected_release/scripts/install-release.sh" >/dev/null
corrected_version=$(readlink "$test_root/home/.local/lib/wayexpand/current")
[ "$corrected_version" != "$first_version" ]
grep -Fx 'echo corrected' "$test_root/home/.local/lib/wayexpand/current/bin/wayexpand-daemon" >/dev/null
# Reinstalling identical content reuses its verified directory.
PATH="$stub_bin:$PATH" HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/config" \
    "$corrected_release/scripts/install-release.sh" >/dev/null
[ "$(readlink "$test_root/home/.local/lib/wayexpand/current")" = "$corrected_version" ]

cat >"$stub_bin/systemctl" <<'EOF'
#!/bin/sh
if [ -n "${SYSTEMCTL_LOG:-}" ]; then
    printf '%s\n' "$*" >>"$SYSTEMCTL_LOG"
fi
case "$*" in
    "--user is-enabled "*|"--user is-active "*) exit 1 ;;
esac
exit 0
EOF
chmod 0755 "$stub_bin/systemctl"

touch "$test_root/71-wayexpand-evdev.rules" "$test_root/69-wayexpand-evdev-uaccess.rules"
gnome_extension_dir="$test_root/custom-data/gnome-shell/extensions/wayexpand-window-tracker@cyberducttape.github.io"
mkdir -p "$gnome_extension_dir"
printf '%s\n' '{"uuid": "wayexpand-window-tracker@cyberducttape.github.io"}' \
    >"$gnome_extension_dir/metadata.json"
printf '%s\n' '// WayExpand GNOME tracker' >"$gnome_extension_dir/extension.js"
printf '%s\n' '// WayExpand notification queue' >"$gnome_extension_dir/notification-queue.js"
printf '%s\n' '// WayExpand keyboard compatibility' >"$gnome_extension_dir/keyboard-compat.js"
# Damaged installation links can dangle. Remove only dangling links that
# still point into the WayExpand payload; leave same-named external links.
library_dir="$test_root/home/.local/lib/wayexpand"
rm -f -- "$test_root/config/systemd/user/wayexpand-input-method.service"
ln -s "$library_dir/missing/systemd/wayexpand-input-method.service" \
    "$test_root/config/systemd/user/wayexpand-input-method.service"
rm -f -- "$test_root/config/systemd/user/wayexpand-evdev.service"
ln -s "$test_root/unrelated-missing.service" \
    "$test_root/config/systemd/user/wayexpand-evdev.service"
rm -f -- "$test_root/custom-data/applications/wayexpand.desktop"
ln -s "$library_dir/missing/desktop/wayexpand.desktop" \
    "$test_root/custom-data/applications/wayexpand.desktop"
rm -f -- "$test_root/home/.local/bin/wayexpand-ibus"
ln -s "$library_dir/missing/bin/wayexpand-ibus" \
    "$test_root/home/.local/bin/wayexpand-ibus"
# The first installers copied a regular legacy unit; uninstall still removes it.
printf '%s\n' '[Unit]' >"$test_root/config/systemd/user/wayexpand.service"
PATH="$stub_bin:$PATH" \
HOME="$test_root/home" \
XDG_CONFIG_HOME="$test_root/config" \
WAYEXPAND_UNINSTALL_GROUPS="wheel input" \
WAYEXPAND_EVDEV_RULE_DEST="$test_root/71-wayexpand-evdev.rules" \
WAYEXPAND_EVDEV_UACCESS_RULE_DEST="$test_root/69-wayexpand-evdev-uaccess.rules" \
"$release_dir/scripts/uninstall-user.sh" >"$test_root/uninstall.out"

grep -F "WayExpand user files were removed." "$test_root/uninstall.out" >/dev/null
grep -F "WARNING: raw-input privileges are still configured:" "$test_root/uninstall.out" >/dev/null
grep -F "is a member of the input group" "$test_root/uninstall.out" >/dev/null
grep -F "WayExpand input-group udev rule is installed" "$test_root/uninstall.out" >/dev/null
grep -F "WayExpand active-seat udev rule is installed" "$test_root/uninstall.out" >/dev/null
grep -F "sudo $release_dir/scripts/install-evdev-permissions.sh --uninstall" "$test_root/uninstall.out" >/dev/null

[ ! -e "$test_root/home/.local/bin/wayexpand" ]
[ ! -e "$test_root/home/.local/bin/wayexpand-daemon" ]
[ ! -e "$test_root/home/.local/bin/wayexpand-ui" ]
[ ! -e "$test_root/home/.local/bin/wayexpand-gui" ]
[ ! -e "$test_root/home/.local/bin/wayexpand-ibus" ]
[ ! -L "$test_root/home/.local/bin/wayexpand-ibus" ]
[ ! -e "$test_root/custom-data/ibus/component/wayexpand.xml" ]
[ ! -e "$gnome_extension_dir/metadata.json" ]
[ ! -e "$gnome_extension_dir/extension.js" ]
[ ! -e "$gnome_extension_dir/notification-queue.js" ]
[ ! -e "$gnome_extension_dir/keyboard-compat.js" ]
[ ! -L "$test_root/custom-data/applications/wayexpand.desktop" ]
[ ! -e "$test_root/custom-data/metainfo/io.github.cyberducttape.WayExpand.metainfo.xml" ]
[ ! -e "$test_root/custom-data/man/man1/wayexpand.1" ]
[ ! -e "$test_root/config/systemd/user/wayexpand-input-method.service" ]
[ -L "$test_root/config/systemd/user/wayexpand-evdev.service" ]
[ "$(readlink "$test_root/config/systemd/user/wayexpand-evdev.service")" = "$test_root/unrelated-missing.service" ]
[ ! -e "$test_root/config/systemd/user/wayexpand-control.service" ]
[ ! -e "$test_root/config/systemd/user/wayexpand.service" ]
[ ! -e "$test_root/config/systemd/user/wayexpand-input-method.service.d/10-xdg-paths.conf" ]
[ ! -e "$test_root/config/systemd/user/wayexpand-evdev.service.d/10-xdg-paths.conf" ]
[ ! -e "$test_root/config/systemd/user/wayexpand-action-broker.service.d/10-xdg-paths.conf" ]
[ -f "$test_root/config/wayexpand/expansions.toml" ]

# An enabled upgrade validates the existing library before replacing any
# installed files. A failed preflight must preserve the current daemon binary.
printf '%s\n' 'existing invalid configuration' >"$test_root/config/wayexpand/expansions.toml"
printf '%s\n' 'installed-daemon-sentinel' >"$test_root/home/.local/bin/wayexpand-daemon"
cat >"$release_dir/bin/wayexpand" <<'EOF'
#!/bin/sh
if [ "${1:-}" = validate ]; then
    exit 1
fi
exit 0
EOF
chmod 0755 "$release_dir/bin/wayexpand"
if PATH="$stub_bin:$PATH" \
    HOME="$test_root/home" \
    XDG_CONFIG_HOME="$test_root/config" \
    "$release_dir/scripts/install-release.sh" --enable --service=wayexpand-input-method.service \
    >/dev/null 2>&1; then
    printf '%s\n' 'installer accepted an invalid configuration during upgrade' >&2
    exit 1
fi
grep -Fx 'installed-daemon-sentinel' "$test_root/home/.local/bin/wayexpand-daemon" >/dev/null

# Restore the successful fake CLI for the remaining stop/uninstall tests.
cat >"$release_dir/bin/wayexpand" <<'EOF'
#!/bin/sh
exit 0
EOF
chmod 0755 "$release_dir/bin/wayexpand"

# A failed stop must fail closed before any executable is removed. This guards
# the rollback invariant that an active capture/injection process is never
# left running with its installed files silently deleted.
mkdir -p "$test_root/home/.local/bin"
printf '#!/bin/sh\nexit 0\n' >"$test_root/home/.local/bin/wayexpand-daemon"
chmod 0755 "$test_root/home/.local/bin/wayexpand-daemon"
cat >"$stub_bin/systemctl" <<'EOF'
#!/bin/sh
case "$*" in
    "--user is-enabled "*) exit 0 ;;
    "--user disable --now "*) exit 1 ;;
    *) exit 1 ;;
esac
EOF
chmod 0755 "$stub_bin/systemctl"
if PATH="$stub_bin:$PATH" \
    HOME="$test_root/home" \
    XDG_CONFIG_HOME="$test_root/config" \
    "$release_dir/scripts/uninstall-user.sh" >/dev/null 2>&1; then
    printf '%s\n' 'uninstaller accepted a failed service stop' >&2
    exit 1
fi
[ -x "$test_root/home/.local/bin/wayexpand-daemon" ]

# A missing user systemd bus must not weaken the same invariant: a manually
# launched daemon is still an active input process and blocks uninstall.
# Simulate the missing bus with a stub. Moving the stub away would expose the
# real systemctl, which disabled the developer's own service in the past.
cat >"$stub_bin/systemctl" <<'EOF'
#!/bin/sh
printf '%s\n' 'Failed to connect to user scope bus via local transport: No such file or directory' >&2
exit 1
EOF
chmod 0755 "$stub_bin/systemctl"
cat >"$stub_bin/ps" <<'EOF'
#!/bin/sh
printf '%s\n' '4242 /tmp/wayexpand-daemon --config /tmp/test.toml'
printf '%s\n' '4243 /tmp/wayexpand-action-broker'
EOF
chmod 0755 "$stub_bin/ps"
if PATH="$stub_bin:$PATH" \
    HOME="$test_root/home" \
    XDG_CONFIG_HOME="$test_root/config" \
    "$release_dir/scripts/uninstall-user.sh" >/dev/null 2>&1; then
    printf '%s\n' 'uninstaller removed files while a manually launched daemon was active' >&2
    exit 1
fi
[ -x "$test_root/home/.local/bin/wayexpand-daemon" ]

printf '%s\n' "release install/uninstall test passed"
