#!/bin/bash
set -euo pipefail
umask 022

if [ "$#" -ne 2 ]; then
    printf '%s\n' "usage: $0 <version> <architecture>" >&2
    exit 2
fi

version=$1
architecture=$2
project_dir=$(pwd -P)
output_dir=${WAYEXPAND_RELEASE_OUTPUT_DIR:-$project_dir}
mkdir -p "$output_dir"
source_date_epoch=${SOURCE_DATE_EPOCH:-0}
case "$source_date_epoch" in
    ''|*[!0-9]*)
        printf '%s\n' "invalid SOURCE_DATE_EPOCH: $source_date_epoch" >&2
        exit 2
        ;;
esac
case "$architecture" in
    x86_64|aarch64) ;;
    *) printf '%s\n' "unsupported release architecture: $architecture" >&2; exit 2 ;;
esac

target_dir=$(cargo metadata --no-deps --format-version 1 \
    | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
if [ -z "$target_dir" ]; then
    printf '%s\n' 'unable to determine Cargo target directory' >&2
    exit 1
fi
if [ -n "${CARGO_BUILD_TARGET:-}" ]; then
    target_dir="$target_dir/$CARGO_BUILD_TARGET"
fi
host_triple=$(rustc -vV | sed -n 's/^host: //p')
build_triple=${CARGO_BUILD_TARGET:-$host_triple}
case "$build_triple" in
    "${architecture}-"*) ;;
    *)
        printf '%s\n' "requested archive architecture $architecture does not match Rust build target $build_triple" >&2
        exit 1
        ;;
esac

root_name="wayexpand-${version}-linux-${architecture}"
root="$output_dir/$root_name"
archive="$root.tar.gz"
if [ -e "$root" ] || [ -e "$archive" ]; then
    printf '%s\n' "release output already exists: $root" >&2
    exit 1
fi

mkdir -p "$root/bin" "$root/systemd" "$root/desktop" "$root/docs" \
    "$root/scripts" "$root/udev" "$root/ibus/component" \
    "$root/libexec/wayexpand-certification/bin" "$root/polkit"
for binary in wayexpand wayexpand-daemon wayexpand-action-broker wayexpand-ui wayexpand-gui wayexpand-ibus; do
install -m 0755 "$target_dir/release/$binary" "$root/bin/"
done
for helper in wx-e2e-sink wx-e2e-type wx-e2e-eis-relay; do
    install -m 0755 "$target_dir/release/$helper" \
        "$root/libexec/wayexpand-certification/bin/$helper"
done
install -m 0755 "$project_dir/scripts/test-kwin-e2e.sh" \
    "$project_dir/scripts/kwin-e2e-session.sh" \
    "$root/libexec/wayexpand-certification/"
install -m 0644 "$project_dir/scripts/e2e-lib.sh" \
    "$project_dir/scripts/kwin-e2e-report.sh" \
    "$root/libexec/wayexpand-certification/"
install -m 0644 "$project_dir/systemd/wayexpand-input-method.service" \
    "$project_dir/systemd/wayexpand-evdev.service" \
    "$project_dir/systemd/wayexpand-control.service" \
    "$project_dir/systemd/wayexpand-action-broker.service" "$root/systemd/"
install -m 0644 "$project_dir/desktop/wayexpand.desktop" "$root/desktop/"
install -m 0644 "$project_dir/installer-components.toml" "$root/installer-components.toml"
install -m 0644 "$project_dir/desktop/wayexpand-ibus.xml" "$root/ibus/component/"
install -m 0644 "$project_dir/polkit/org.wayexpand.action.policy" "$root/polkit/"
install -m 0644 "$project_dir/io.github.cyberducttape.WayExpand.metainfo.xml" "$root/"
for size in 16x16 24x24 32x32 48x48 64x64 128x128 256x256 512x512; do
    mkdir -p "$root/icons/hicolor/$size/apps"
    install -m 0644 "$project_dir/assets/icon/hicolor/$size/apps/wayexpand.png" \
        "$root/icons/hicolor/$size/apps/wayexpand.png"
done
install -m 0644 "$project_dir/README.md" "$project_dir/LICENSE" \
    "$project_dir/SECURITY.md" "$project_dir/CHANGELOG.md" "$root/"
install -m 0600 "$project_dir/expansions.toml" "$root/expansions.toml"
install -m 0600 "$project_dir/broker.toml.example" "$root/broker.toml.example"
install -m 0755 "$project_dir/scripts/install-release.sh" "$root/scripts/"
install -m 0644 "$project_dir/scripts/desktop-compatibility.sh" "$root/scripts/"
install -m 0755 "$project_dir/scripts/install-xdg-systemd-dropins.sh" "$root/scripts/"
install -m 0755 "$project_dir/scripts/write-user-desktop-entry.sh" "$root/scripts/"
install -m 0755 "$project_dir/scripts/hash-install-payload.sh" "$root/scripts/"
install -m 0755 "$project_dir/scripts/uninstall-user.sh" "$root/scripts/"
install -m 0755 "$project_dir/scripts/install-evdev-permissions.sh" "$root/scripts/"
install -m 0644 "$project_dir/udev/71-wayexpand-evdev.rules" "$root/udev/"
install -m 0644 "$project_dir/udev/69-wayexpand-evdev-uaccess.rules" "$root/udev/"
cp -R "$project_dir/docs/." "$root/docs/"
rm -rf "$root/docs/archive"
test ! -e "$root/docs/archive"

(cd "$output_dir" && \
    tar --sort=name --mtime="@${source_date_epoch}" \
        --owner=0 --group=0 --numeric-owner -cf - "$root_name") \
    | gzip -n >"$archive"
if tar -tzf "$archive" | grep -E '(^|/)\.git(/|$)|(^|/)docs/archive(/|$)' >/dev/null; then
    printf '%s\n' "release archive contains excluded repository content" >&2
    exit 1
fi
(cd "$output_dir" && sha256sum "$root_name.tar.gz" > "$root_name.tar.gz.sha256")
