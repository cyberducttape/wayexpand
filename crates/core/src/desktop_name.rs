//! Which desktop `XDG_CURRENT_DESKTOP` names.
//!
//! Every crate that has to recognize a desktop by name uses this parser, so
//! capture, window tracking, setup and diagnostics cannot disagree. A name is
//! only a label: it can be inherited by a nested session, so callers still
//! weigh it against live evidence such as a compositor's IPC socket.

/// A desktop or compositor WayExpand recognizes by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopName {
    KdePlasma,
    Gnome,
    Cosmic,
    Niri,
    Labwc,
    Wayfire,
    Hyprland,
    River,
    Sway,
    Mir,
}

impl DesktopName {
    /// Parse an `XDG_CURRENT_DESKTOP` value. Components are separated by `:`
    /// (`;` in some session files) and compared whole, ignoring case: a name
    /// that merely contains a desktop's, such as `not-wayfire`, is not it.
    pub fn parse(current_desktop: &str) -> Option<Self> {
        let value = current_desktop.to_ascii_lowercase();
        let names: Vec<&str> = value.split([':', ';']).map(str::trim).collect();
        // In order of precedence when a value names several.
        [
            (Self::KdePlasma, ["kde", "plasma"].as_slice()),
            (Self::Gnome, &["gnome"]),
            (Self::Cosmic, &["cosmic"]),
            (Self::Niri, &["niri"]),
            (Self::Labwc, &["labwc"]),
            // Wayfire's session file says "Wayfire:wlroots"; older Raspberry
            // Pi OS releases use "LXDE-pi-wayfire".
            (Self::Wayfire, &["wayfire", "lxde-pi-wayfire"]),
            (Self::Hyprland, &["hyprland", "hypr"]),
            (Self::River, &["river"]),
            (Self::Sway, &["sway"]),
            // miracle-wm says "mir:miracle-wm".
            (Self::Mir, &["mir", "miracle-wm"]),
        ]
        .into_iter()
        .find(|(_, known)| names.iter().any(|name| known.contains(name)))
        .map(|(desktop, _)| desktop)
    }

    /// [`Self::parse`] of this process's `XDG_CURRENT_DESKTOP`.
    pub fn current() -> Option<Self> {
        Self::parse(&std::env::var("XDG_CURRENT_DESKTOP").ok()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_components_name_a_desktop_and_fragments_never_do() {
        for (value, expected) in [
            ("KDE", Some(DesktopName::KdePlasma)),
            ("ubuntu:GNOME", Some(DesktopName::Gnome)),
            ("GNOME-Classic:GNOME", Some(DesktopName::Gnome)),
            ("COSMIC", Some(DesktopName::Cosmic)),
            ("labwc:wlroots", Some(DesktopName::Labwc)),
            ("Wayfire:wlroots", Some(DesktopName::Wayfire)),
            ("LXDE-pi-wayfire", Some(DesktopName::Wayfire)),
            ("miracle-wm;mir", Some(DesktopName::Mir)),
            ("", None),
            ("not-wayfire", None),
            ("foo-gnome", None),
            ("NotKDE", None),
            ("admiral", None),
        ] {
            assert_eq!(DesktopName::parse(value), expected, "{value:?}");
        }
    }
}
