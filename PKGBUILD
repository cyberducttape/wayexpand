# Maintainer: Stephan Loesevitz <stephan.loesevitz at gmail dot com>
pkgname=wayexpand
pkgver=1.3.8
pkgrel=1
pkgdesc="A privacy-first, Wayland-native text expander for Linux"
arch=('x86_64' 'aarch64')
url="https://github.com/cyberducttape/wayexpand"
license=('MIT')
depends=(
    'wayland'
    'libxkbcommon'
    'glibc'
)
makedepends=(
    'rust'
    'cargo'
    'pkg-config'
)
optdepends=(
    'systemd: for user service support'
    'ibus: for native GNOME IBus input method integration'
    'kwin: for isolated headless compositor certification'
    'jq: for the isolated certification harness'
    'wl-clipboard: for the certification harness clipboard scenarios'
    'polkit: for action-specific authorization of broker actions'
    'tzdata: time zones in date variables'
)
# The tests read the system tz database.
checkdepends=('tzdata')
source=("https://github.com/cyberducttape/wayexpand/releases/download/1.3.8/wayexpand-1.3.8.tar.gz")
sha256sums=('d99d35d55cc37ba813afe483b44f52560d6cec2ecaee39d75bbf553aa8d25a64')
conflicts=('wayexpand-git')

prepare() {
    cd "${pkgname}-${pkgver}"
    cargo fetch --locked
}

build() {
    cd "${pkgname}-${pkgver}"
    cargo build --release --frozen -p wayexpand -p wayexpand-daemon -p action-broker -p wayexpand-ui -p wayexpand-gui -p wayexpand-backend-ibus -p wayexpand-e2e
}

check() {
    cd "${pkgname}-${pkgver}"
    # Package builds do not run inside a delegated systemd cgroup, so command
    # tests use process-group containment, as debian/rules does.
    WAYEXPAND_PROCESS_CGROUP=disabled cargo test --release --frozen --workspace
}

package() {
    cd "${pkgname}-${pkgver}"

    # Install binaries
    install -Dm755 target/release/wayexpand "${pkgdir}/usr/bin/wayexpand"
    install -Dm755 target/release/wayexpand-daemon "${pkgdir}/usr/bin/wayexpand-daemon"
    install -Dm755 target/release/wayexpand-action-broker "${pkgdir}/usr/bin/wayexpand-action-broker"
    install -Dm755 target/release/wayexpand-gui "${pkgdir}/usr/bin/wayexpand-gui"
    install -Dm755 target/release/wayexpand-ui "${pkgdir}/usr/bin/wayexpand-ui"
    install -Dm755 target/release/wayexpand-ibus "${pkgdir}/usr/bin/wayexpand-ibus"
    install -Dm755 target/release/wx-e2e-sink "${pkgdir}/usr/libexec/wayexpand-certification/bin/wx-e2e-sink"
    install -Dm755 target/release/wx-e2e-type "${pkgdir}/usr/libexec/wayexpand-certification/bin/wx-e2e-type"
    install -Dm755 target/release/wx-e2e-eis-relay "${pkgdir}/usr/libexec/wayexpand-certification/bin/wx-e2e-eis-relay"
    install -Dm755 scripts/test-kwin-e2e.sh "${pkgdir}/usr/libexec/wayexpand-certification/test-kwin-e2e.sh"
    install -Dm755 scripts/kwin-e2e-session.sh "${pkgdir}/usr/libexec/wayexpand-certification/kwin-e2e-session.sh"
    install -Dm644 scripts/e2e-lib.sh "${pkgdir}/usr/libexec/wayexpand-certification/e2e-lib.sh"
    install -Dm644 scripts/kwin-e2e-report.sh "${pkgdir}/usr/libexec/wayexpand-certification/kwin-e2e-report.sh"

    # Install desktop entry
    install -Dm644 desktop/wayexpand.desktop "${pkgdir}/usr/share/applications/wayexpand.desktop"
    install -Dm644 installer-components.toml "${pkgdir}/usr/share/wayexpand/installer-components.toml"
    install -Dm644 schemas/wayexpand-config.schema.json "${pkgdir}/usr/share/wayexpand/schemas/wayexpand-config.schema.json"
    install -Dm644 skills/wayexpand/SKILL.md "${pkgdir}/usr/share/wayexpand/skills/wayexpand/SKILL.md"
    install -Dm644 polkit/org.wayexpand.action.policy \
        "${pkgdir}/usr/share/polkit-1/actions/org.wayexpand.action.policy"
    install -Dm644 desktop/wayexpand-ibus.xml "${pkgdir}/usr/share/ibus/component/wayexpand-ibus.xml"
    install -Dm644 gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/metadata.json "${pkgdir}/usr/share/gnome-shell/extensions/wayexpand-window-tracker@cyberducttape.github.io/metadata.json"
    install -Dm644 gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/extension.js "${pkgdir}/usr/share/gnome-shell/extensions/wayexpand-window-tracker@cyberducttape.github.io/extension.js"
    install -Dm644 gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/notification-queue.js "${pkgdir}/usr/share/gnome-shell/extensions/wayexpand-window-tracker@cyberducttape.github.io/notification-queue.js"
    install -Dm644 gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/keyboard-compat.js "${pkgdir}/usr/share/gnome-shell/extensions/wayexpand-window-tracker@cyberducttape.github.io/keyboard-compat.js"
    install -Dm644 io.github.cyberducttape.WayExpand.metainfo.xml \
        "${pkgdir}/usr/share/metainfo/io.github.cyberducttape.WayExpand.metainfo.xml"
    install -Dm644 docs/wayexpand.1 "${pkgdir}/usr/share/man/man1/wayexpand.1"

    # Install application icon at every size the desktop entry's Icon=
    # lookup can resolve to; without these the app shows a generic icon.
    for size in 16x16 24x24 32x32 48x48 64x64 128x128 256x256 512x512; do
        install -Dm644 "assets/icon/hicolor/${size}/apps/wayexpand.png" \
            "${pkgdir}/usr/share/icons/hicolor/${size}/apps/wayexpand.png"
    done

    # Install systemd user units
    install -Dm644 systemd/wayexpand-input-method.service "${pkgdir}/usr/lib/systemd/user/wayexpand-input-method.service"
    install -Dm644 systemd/wayexpand-evdev.service "${pkgdir}/usr/lib/systemd/user/wayexpand-evdev.service"
    install -Dm644 systemd/wayexpand-control.service "${pkgdir}/usr/lib/systemd/user/wayexpand-control.service"
    install -Dm644 systemd/wayexpand-action-broker.service "${pkgdir}/usr/lib/systemd/user/wayexpand-action-broker.service"
    # The source units target the user-local install layout used by the
    # release scripts. Distro packages must bind them to the package-owned
    # binaries so a user-local install cannot shadow an installed update.
    sed -i -e 's#%h/.local/lib/wayexpand/current/bin/#/usr/bin/#g' -e 's#%h/.local/bin/#/usr/bin/#g' \
        "${pkgdir}/usr/lib/systemd/user/wayexpand-input-method.service" \
        "${pkgdir}/usr/lib/systemd/user/wayexpand-evdev.service" \
        "${pkgdir}/usr/lib/systemd/user/wayexpand-control.service" \
        "${pkgdir}/usr/lib/systemd/user/wayexpand-action-broker.service"

    # Ship evdev policies inertly. Installing WayExpand must not change raw
    # input authorization; the explicit helper copies a selected policy into
    # /etc/udev/rules.d when the user opts in.
    install -Dm644 udev/71-wayexpand-evdev.rules "${pkgdir}/usr/share/wayexpand/udev/71-wayexpand-evdev.rules"
    install -Dm644 udev/69-wayexpand-evdev-uaccess.rules "${pkgdir}/usr/share/wayexpand/udev/69-wayexpand-evdev-uaccess.rules"
    install -Dm755 scripts/install-evdev-permissions.sh "${pkgdir}/usr/bin/wayexpand-install-evdev-access"

    # Install documentation
    install -Dm644 README.md "${pkgdir}/usr/share/doc/wayexpand/README.md"
    install -Dm644 LICENSE "${pkgdir}/usr/share/licenses/wayexpand/LICENSE"

    # Install example configuration
    install -Dm644 expansions.toml "${pkgdir}/etc/wayexpand/expansions.toml.example"
    install -Dm600 broker.toml.example "${pkgdir}/etc/wayexpand/broker.toml.example"
}
