FROM registry.fedoraproject.org/fedora:44
RUN dnf -y --setopt=install_weak_deps=False install sway labwc wayfire niri cosmic-comp weston kwin jq libxkbcommon wl-clipboard mesa-dri-drivers util-linux procps-ng git dbus-daemon glib2 && dnf clean all
RUN setcap -r /usr/bin/sway && setcap -r /usr/bin/kwin_wayland
RUN useradd -u 1000 -m audit
WORKDIR /workspace
USER audit
