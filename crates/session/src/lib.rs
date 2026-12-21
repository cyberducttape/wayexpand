//! Which compositor owns this session, and which focused-window bridge
//! belongs to it.
//!
//! The daemon, the CLI, the GUI and the IBus service all use this resolver,
//! so they cannot follow different compositors in a nested session. It is a
//! crate of its own because `wayexpand-backend-selection` depends on the IBus
//! backend, which needs the same answer.

mod display;

pub use display::wayland_display_server_pid;
use std::{
    cell::OnceCell,
    env, fs,
    path::{Path, PathBuf},
};
use wayexpand_backend_cosmic_window::CosmicWindowTracker;
use wayexpand_backend_gnome_window::GnomeWindowTracker;
use wayexpand_backend_ipc_window::{HyprlandWindowTracker, NiriWindowTracker, SwayWindowTracker};
use wayexpand_backend_kwin_window::KwinWindowTracker;
use wayexpand_backend_toplevel_window::ToplevelWindowTracker;
use wayexpand_backend_x11::X11WindowTracker;
use wayexpand_core::WindowTracker;

/// The focused-window bridge a desktop session uses for `app_filter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowTrackerKind {
    /// KDE Plasma: a KWin script over `org.kde.kwin.Scripting`.
    Kwin,
    /// GNOME: the WayExpand GNOME Shell extension.
    GnomeShell,
    /// Sway: window events on the i3-compatible IPC socket (`$SWAYSOCK`).
    Sway,
    /// Hyprland: the event socket under `$XDG_RUNTIME_DIR/hypr`.
    Hyprland,
    /// COSMIC: `ext_foreign_toplevel_list_v1` with COSMIC's toplevel state.
    Cosmic,
    /// niri: the JSON event stream on `$NIRI_SOCKET`.
    Niri,
    /// labwc and Wayfire, wlroots compositors without a default focus IPC:
    /// `wlr-foreign-toplevel-management-unstable-v1`.
    WlrToplevel,
    /// X11: the window manager's EWMH `_NET_ACTIVE_WINDOW`.
    X11,
}

impl WindowTrackerKind {
    /// The bridge for this session's desktop, if WayExpand has one.
    pub fn for_session() -> Option<Self> {
        Self::for_compositor(Compositor::detect())
    }

    /// The bridge for `compositor`. Mir has none yet: miracle-wm's
    /// Sway-compatible IPC has not been verified as a focus source.
    pub fn for_compositor(compositor: Compositor) -> Option<Self> {
        match compositor {
            Compositor::KdePlasma => Some(Self::Kwin),
            Compositor::Gnome => Some(Self::GnomeShell),
            Compositor::Sway => Some(Self::Sway),
            Compositor::Hyprland => Some(Self::Hyprland),
            Compositor::Cosmic => Some(Self::Cosmic),
            Compositor::Niri => Some(Self::Niri),
            Compositor::Labwc | Compositor::Wayfire => Some(Self::WlrToplevel),
            Compositor::X11 => Some(Self::X11),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Kwin => "KWin scripting bridge",
            Self::GnomeShell => "GNOME Shell extension",
            Self::Sway => "Sway IPC",
            Self::Hyprland => "Hyprland IPC",
            Self::Cosmic => "COSMIC toplevel info",
            Self::Niri => "niri IPC",
            Self::WlrToplevel => "wlr foreign toplevel",
            Self::X11 => "X11 EWMH",
        }
    }

    /// A bounded, side-effect-free availability check.
    pub fn probe(self) -> Result<(), String> {
        match self {
            Self::Kwin => KwinWindowTracker::probe().map_err(|error| error.to_string()),
            Self::GnomeShell => GnomeWindowTracker::probe().map_err(|error| error.to_string()),
            Self::Sway => SwayWindowTracker::probe().map_err(|error| error.to_string()),
            Self::Hyprland => HyprlandWindowTracker::probe().map_err(|error| error.to_string()),
            Self::Cosmic => CosmicWindowTracker::probe().map_err(|error| error.to_string()),
            Self::Niri => NiriWindowTracker::probe().map_err(|error| error.to_string()),
            Self::WlrToplevel => ToplevelWindowTracker::probe().map_err(|error| error.to_string()),
            Self::X11 => X11WindowTracker::probe().map_err(|error| error.to_string()),
        }
    }

    /// Connect the bridge after a successful [`Self::probe`].
    pub fn connect(self) -> Result<Box<dyn WindowTracker>, String> {
        fn boxed<T: WindowTracker + 'static, E: std::fmt::Display>(
            tracker: Result<T, E>,
        ) -> Result<Box<dyn WindowTracker>, String> {
            tracker
                .map(|tracker| Box::new(tracker) as Box<dyn WindowTracker>)
                .map_err(|error| error.to_string())
        }
        self.probe()?;
        match self {
            Self::Kwin => boxed(KwinWindowTracker::new()),
            Self::GnomeShell => boxed(GnomeWindowTracker::new()),
            Self::Sway => boxed(SwayWindowTracker::new()),
            Self::Hyprland => boxed(HyprlandWindowTracker::new()),
            Self::Cosmic => boxed(CosmicWindowTracker::new()),
            Self::Niri => boxed(NiriWindowTracker::new()),
            Self::WlrToplevel => boxed(ToplevelWindowTracker::new()),
            Self::X11 => boxed(X11WindowTracker::new()),
        }
    }
}

/// How [`Compositor::resolve`] decided, or why it could not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionResolution {
    /// The evidence identifies this session's compositor.
    Resolved(Compositor),
    /// Nothing names a compositor, and none on the session bus owns the
    /// display.
    MissingMetadata,
    /// Live endpoints of more than one compositor reached this process, as
    /// in a nested session that inherited its parent's environment.
    ConflictingEndpoints,
    /// Something names a compositor that could not be confirmed to own this
    /// session's display, or that WayExpand does not recognize.
    Unverified,
}

impl SessionResolution {
    pub fn compositor(self) -> Compositor {
        match self {
            Self::Resolved(compositor) => compositor,
            _ => Compositor::Unknown,
        }
    }
}

/// Best-effort classification of the compositor that owns this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Compositor {
    KdePlasma,
    Sway,
    Hyprland,
    River,
    Gnome,
    Cosmic,
    Niri,
    Labwc,
    Wayfire,
    /// Mir-based compositors such as miracle-wm. Mir's input-method keyboard
    /// grab also captures keys from the input method's own virtual keyboard,
    /// and Mir has no EIS server, so no capture route has safe key
    /// pass-through there yet.
    Mir,
    X11,
    #[default]
    Unknown,
}

impl Compositor {
    pub fn name(self) -> &'static str {
        match self {
            Self::KdePlasma => "KDE Plasma",
            Self::Sway => "Sway/wlroots",
            Self::Hyprland => "Hyprland/wlroots",
            Self::River => "river/wlroots",
            Self::Gnome => "GNOME",
            Self::Cosmic => "COSMIC",
            Self::Niri => "niri",
            Self::Labwc => "labwc/wlroots",
            Self::Wayfire => "Wayfire/wlroots",
            Self::Mir => "Mir",
            Self::X11 => "X11",
            Self::Unknown => "unknown",
        }
    }

    /// Whether this session has a native layout provider used by evdev and
    /// uinput. This is discovery evidence; runtime layout snapshots remain
    /// authoritative and fail closed when unavailable.
    pub fn has_keyboard_layout_provider(self) -> bool {
        matches!(
            self,
            Self::KdePlasma | Self::Sway | Self::Hyprland | Self::Niri | Self::Gnome | Self::X11
        )
    }

    pub fn detect() -> Self {
        Self::resolve().compositor()
    }

    /// Resolve this session's compositor, and say why when it cannot be.
    pub fn resolve() -> SessionResolution {
        // A live compositor IPC endpoint is stronger evidence than a desktop
        // label, which may be inherited by nested sessions. Keep the probes
        // bounded and side-effect free, then use the exact same result for
        // layout-provider selection and route planning.
        let display = OnceCell::new();
        let display_pid = || *display.get_or_init(wayland_display_server_pid);
        let labwc = labwc_endpoint(
            env::var_os("LABWC_PID").as_deref(),
            |pid| fs::read_to_string(format!("/proc/{pid}/comm")).ok(),
            display_pid,
        );
        let labwc_valid = labwc == LabwcEndpoint::OwnsDisplay;
        // A reachable IPC socket proves a compositor runs, not that it serves
        // this display: a nested session can inherit its parent's. Refuse an
        // endpoint whose server is known to differ from the display's.
        let foreign = |socket: Option<&Path>| {
            endpoint_is_foreign(display_pid(), socket.and_then(display::socket_server_pid))
        };
        let miracle_socket = env::var_os("MIRACLESOCK").map(PathBuf::from);
        let miracle_valid = miracle_socket
            .as_deref()
            .is_some_and(|socket| SwayWindowTracker::probe_at(socket).is_ok())
            && !foreign(miracle_socket.as_deref());
        let hyprland_valid = env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
            && WindowTrackerKind::Hyprland.probe().is_ok()
            && !foreign(HyprlandWindowTracker::request_socket().as_deref());
        let sway_socket = env::var_os("SWAYSOCK").map(PathBuf::from);
        let sway_is_miracle_alias = match (&sway_socket, &miracle_socket) {
            (Some(sway), Some(miracle)) => sway == miracle,
            _ => false,
        };
        let sway_valid = !sway_is_miracle_alias
            && sway_socket.is_some()
            && WindowTrackerKind::Sway.probe().is_ok()
            && !foreign(sway_socket.as_deref());
        let niri_socket = env::var_os("NIRI_SOCKET").map(PathBuf::from);
        let niri_valid = niri_socket.is_some()
            && WindowTrackerKind::Niri.probe().is_ok()
            && !foreign(niri_socket.as_deref());
        let desktop = Self::detect_from(|name| match name {
            // Resolve desktop metadata separately from IPC variables. A
            // nested compositor can inherit a live, reachable socket from
            // its parent session; reachability alone does not prove it owns
            // the current Wayland display.
            "LABWC_PID" if !labwc_valid => None,
            "MIRACLESOCK" if !miracle_valid => None,
            "SWAYSOCK" | "HYPRLAND_INSTANCE_SIGNATURE" | "NIRI_SOCKET" => None,
            _ => env::var_os(name),
        });
        let mut endpoints = Vec::with_capacity(5);
        for (valid, compositor) in [
            (labwc_valid, Self::Labwc),
            (miracle_valid, Self::Mir),
            (hyprland_valid, Self::Hyprland),
            (sway_valid, Self::Sway),
            (niri_valid, Self::Niri),
        ] {
            if valid {
                endpoints.push(compositor);
            }
        }
        if endpoints.len() > 1 {
            // More than one live IPC endpoint can mean this process inherited
            // a parent compositor's environment. Reachability does not tell
            // us which endpoint owns the current Wayland display.
            return SessionResolution::ConflictingEndpoints;
        }
        let endpoint = Self::unique_endpoint(endpoints.iter().copied());
        if endpoint == Some(Self::Labwc) {
            // labwc is also used underneath desktops whose XDG_CURRENT_DESKTOP
            // names GNOME, Budgie, or Xfce. Its PID, shown to own this
            // display, is the stronger session marker in that case.
            return SessionResolution::Resolved(Self::Labwc);
        }
        match Self::resolve_desktop_and_endpoint(desktop, endpoint) {
            Self::Unknown if names_no_compositor(|name| env::var_os(name)) => {
                // ibus-daemon and user services can start before the session
                // exports its desktop name. KWin and GNOME Shell are then
                // found on the session bus, but only the one serving this
                // display counts; answering first proves nothing.
                resolve_from_bus_owners(
                    display_pid(),
                    || display::bus_name_owner_pid("org.kde.KWin"),
                    || display::bus_name_owner_pid("org.gnome.Shell"),
                )
            }
            Self::Unknown => SessionResolution::Unverified,
            // A desktop label can be inherited too. Where the compositor's
            // bus name and the display both name a process, they must agree.
            Self::Gnome
                if endpoint_is_foreign(
                    display_pid(),
                    display::bus_name_owner_pid("org.gnome.Shell"),
                ) =>
            {
                SessionResolution::Unverified
            }
            Self::KdePlasma
                if endpoint_is_foreign(
                    display_pid(),
                    display::bus_name_owner_pid("org.kde.KWin"),
                ) =>
            {
                SessionResolution::Unverified
            }
            compositor => SessionResolution::Resolved(compositor),
        }
    }

    fn unique_endpoint(endpoints: impl IntoIterator<Item = Self>) -> Option<Self> {
        let mut endpoints = endpoints.into_iter();
        let first = endpoints.next()?;
        endpoints.next().is_none().then_some(first)
    }

    fn resolve_desktop_and_endpoint(desktop: Self, endpoint: Option<Self>) -> Self {
        if matches!(desktop, Self::Sway | Self::Hyprland | Self::Niri) && endpoint != Some(desktop)
        {
            // Those layout providers require their compositor IPC endpoint;
            // a desktop label alone cannot establish that its socket reached
            // this process or that the session environment is current.
            return Self::Unknown;
        }
        match endpoint {
            Some(endpoint) if desktop == Self::Unknown => endpoint,
            Some(endpoint) if endpoint != desktop => Self::Unknown,
            _ => desktop,
        }
    }

    /// [`Self::detect`] over an arbitrary environment, for tests.
    fn detect_from(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        let set = |name: &str| var(name).is_some_and(|value| !value.is_empty());
        // An X11 session: an X display and no Wayland one. Its desktop name
        // (GNOME, KDE, Xfce...) names the desktop, not a Wayland compositor,
        // so it must not select that compositor's Wayland routes. Xwayland
        // sets DISPLAY inside Wayland sessions, which also set
        // WAYLAND_DISPLAY.
        if set("DISPLAY")
            && !set("WAYLAND_DISPLAY")
            && !set("WAYLAND_SOCKET")
            && !var("XDG_SESSION_TYPE").is_some_and(|kind| kind.eq_ignore_ascii_case("wayland"))
        {
            return Self::X11;
        }
        // labwc exports its PID to its clients and to user services, and
        // removes it on exit. Desktops built on labwc (LXQt, Budgie, Xfce,
        // Raspberry Pi OS) set their own XDG_CURRENT_DESKTOP, which may name
        // another desktop (Budgie's includes "GNOME"), so this comes first.
        if set("LABWC_PID") {
            return Self::Labwc;
        }
        if let Some(desktop) = var("XDG_CURRENT_DESKTOP").and_then(|value| value.into_string().ok())
        {
            use wayexpand_core::DesktopName;
            if let Some(desktop) = DesktopName::parse(&desktop) {
                return match desktop {
                    DesktopName::KdePlasma => Self::KdePlasma,
                    DesktopName::Gnome => Self::Gnome,
                    DesktopName::Cosmic => Self::Cosmic,
                    DesktopName::Niri => Self::Niri,
                    DesktopName::Labwc => Self::Labwc,
                    DesktopName::Wayfire => Self::Wayfire,
                    DesktopName::Hyprland => Self::Hyprland,
                    DesktopName::River => Self::River,
                    DesktopName::Sway => Self::Sway,
                    DesktopName::Mir => Self::Mir,
                };
            }
        }

        // Sway, Hyprland and niri set these for their own clients (Sway
        // often leaves XDG_CURRENT_DESKTOP unset). Each names a live IPC
        // socket of that exact compositor, so it is direct evidence, not a
        // guess. miracle-wm also sets SWAYSOCK for its Sway-compatible IPC,
        // so its own MIRACLESOCK is checked first.
        if set("HYPRLAND_INSTANCE_SIGNATURE") {
            return Self::Hyprland;
        }
        if set("NIRI_SOCKET") {
            return Self::Niri;
        }
        if set("MIRACLESOCK") {
            return Self::Mir;
        }
        if set("SWAYSOCK") {
            return Self::Sway;
        }

        // Check for Wayland before X11. Modern Wayland sessions often have
        // both WAYLAND_DISPLAY and DISPLAY set (XWayland), so checking DISPLAY
        // first would incorrectly label Wayland+XWayland as pure X11.
        if var("WAYLAND_DISPLAY").is_some() || var("WAYLAND_SOCKET").is_some() {
            return Self::Unknown;
        }

        // A Wayland session identifies the display protocol, not the
        // compositor or its implementation family. Do not turn an
        // unrecognized compositor into Sway/wlroots based on environment
        // variables alone; protocol probes and explicit desktop identifiers
        // are the only evidence used for a concrete classification.
        if var("DISPLAY").is_some() {
            return Self::X11;
        }
        Self::Unknown
    }
}

/// What `LABWC_PID` shows about this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LabwcEndpoint {
    /// Unset, malformed, or no labwc process has that PID.
    Absent,
    /// That labwc serves this session's Wayland display.
    OwnsDisplay,
    /// A labwc runs, but this session's display belongs to another process
    /// or could not be asked: an environment inherited by a nested session.
    Unverified,
}

fn labwc_endpoint(
    value: Option<&std::ffi::OsStr>,
    read_comm: impl FnOnce(u32) -> Option<String>,
    display_pid: impl FnOnce() -> Option<u32>,
) -> LabwcEndpoint {
    let Some(pid) = value
        .and_then(|value| value.to_str())
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|pid| *pid > 0)
        .filter(|pid| read_comm(*pid).is_some_and(|comm| comm.trim() == "labwc"))
    else {
        return LabwcEndpoint::Absent;
    };
    if display_pid() == Some(pid) {
        LabwcEndpoint::OwnsDisplay
    } else {
        LabwcEndpoint::Unverified
    }
}

/// Whether the environment says nothing about which compositor this is.
pub fn names_no_compositor(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    [
        "XDG_CURRENT_DESKTOP",
        "HYPRLAND_INSTANCE_SIGNATURE",
        "NIRI_SOCKET",
        "MIRACLESOCK",
        "SWAYSOCK",
        "LABWC_PID",
    ]
    .iter()
    .all(|name| var(name).is_none_or(|value| value.is_empty()))
}

/// The session-bus compositor that serves `display`, if exactly one does.
/// The bus is asked only once the display's owner is known.
/// Whether an endpoint is known to belong to another compositor than the one
/// serving this display. Unknown on either side is not evidence either way,
/// so the caller's other checks decide.
fn endpoint_is_foreign(display: Option<u32>, owner: Option<u32>) -> bool {
    match (display, owner) {
        (Some(display), Some(owner)) => !display::served_by(display, owner, display::parent_pid),
        _ => false,
    }
}

fn resolve_from_bus_owners(
    display: Option<u32>,
    kwin: impl FnOnce() -> Option<u32>,
    shell: impl FnOnce() -> Option<u32>,
) -> SessionResolution {
    let Some(display) = display else {
        return SessionResolution::Unverified;
    };
    let serves = |owner: Option<u32>| {
        owner.is_some_and(|owner| display::served_by(display, owner, display::parent_pid))
    };
    match (serves(kwin()), serves(shell())) {
        (true, false) => SessionResolution::Resolved(Compositor::KdePlasma),
        (false, true) => SessionResolution::Resolved(Compositor::Gnome),
        (false, false) => SessionResolution::MissingMetadata,
        (true, true) => SessionResolution::Unverified,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect_in(pairs: &[(&str, &str)]) -> Compositor {
        Compositor::detect_from(|name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).into())
        })
    }

    #[test]
    fn an_x11_session_is_x11_whatever_its_desktop_name() {
        for desktop in ["GNOME", "KDE", "XFCE", "X-Cinnamon", "ubuntu:GNOME"] {
            assert_eq!(
                detect_in(&[("XDG_CURRENT_DESKTOP", desktop), ("DISPLAY", ":0")]),
                Compositor::X11,
                "{desktop}"
            );
        }
        assert_eq!(
            detect_in(&[("DISPLAY", ":0"), ("XDG_SESSION_TYPE", "x11")]),
            Compositor::X11
        );
        // Xwayland's DISPLAY inside a Wayland session.
        assert_eq!(
            detect_in(&[
                ("XDG_CURRENT_DESKTOP", "KDE"),
                ("DISPLAY", ":0"),
                ("WAYLAND_DISPLAY", "wayland-0"),
            ]),
            Compositor::KdePlasma
        );
        // A Wayland session whose WAYLAND_DISPLAY did not reach this process
        // is still not X11.
        assert_eq!(
            detect_in(&[
                ("XDG_CURRENT_DESKTOP", "GNOME"),
                ("DISPLAY", ":0"),
                ("XDG_SESSION_TYPE", "wayland"),
            ]),
            Compositor::Gnome
        );
    }

    #[test]
    fn miracle_wm_is_mir_although_it_exports_swaysock() {
        let socket = "/run/user/1000/miracle-wm-ipc.1000.42.sock";
        // What a miracle-wm session gives its clients.
        assert_eq!(
            detect_in(&[
                ("XDG_CURRENT_DESKTOP", "mir:miracle-wm"),
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("SWAYSOCK", socket),
                ("I3SOCK", socket),
                ("MIRACLESOCK", socket),
            ]),
            Compositor::Mir
        );
        // The same without a desktop name, as a bare `miracle-wm` launch.
        assert_eq!(
            detect_in(&[("SWAYSOCK", socket), ("MIRACLESOCK", socket)]),
            Compositor::Mir
        );
        assert_eq!(
            detect_in(&[("XDG_CURRENT_DESKTOP", "miracle-wm;mir")]),
            Compositor::Mir
        );
        // "mir" only as a whole name, and real Sway is still Sway.
        assert_eq!(
            detect_in(&[("XDG_CURRENT_DESKTOP", "admiral"), ("WAYLAND_DISPLAY", "w")]),
            Compositor::Unknown
        );
        assert_eq!(
            detect_in(&[("SWAYSOCK", "/run/user/1000/sway-ipc.sock")]),
            Compositor::Sway
        );
    }

    #[test]
    fn desktop_detection_matches_components_not_substrings() {
        for desktop in [
            "foo-gnome",
            "NotKDE",
            "X-Hyprland",
            "not-wayfire",
            "wayfire-test",
        ] {
            assert_eq!(
                detect_in(&[("XDG_CURRENT_DESKTOP", desktop), ("WAYLAND_DISPLAY", "wayland-0")]),
                Compositor::Unknown,
                "a desktop name embedded in another identifier must not select a provider: {desktop}"
            );
        }
        for desktop in ["Wayfire:wlroots", "LXDE-pi-wayfire"] {
            assert_eq!(
                detect_in(&[
                    ("XDG_CURRENT_DESKTOP", desktop),
                    ("WAYLAND_DISPLAY", "wayland-0")
                ]),
                Compositor::Wayfire,
            );
        }
        for (desktop, expected) in [
            ("GNOME", Compositor::Gnome),
            ("KDE:Plasma", Compositor::KdePlasma),
            ("Hyprland:Wayland", Compositor::Hyprland),
            ("Budgie:GNOME", Compositor::Gnome),
        ] {
            assert_eq!(
                detect_in(&[
                    ("XDG_CURRENT_DESKTOP", desktop),
                    ("WAYLAND_DISPLAY", "wayland-0")
                ]),
                expected
            );
        }
        assert!(Compositor::Sway.has_keyboard_layout_provider());
        assert!(Compositor::Niri.has_keyboard_layout_provider());
        assert_eq!(
            Compositor::unique_endpoint([Compositor::Hyprland]),
            Some(Compositor::Hyprland)
        );
        assert_eq!(
            Compositor::unique_endpoint([Compositor::Hyprland, Compositor::Sway]),
            None,
            "conflicting reachable endpoints must not be resolved by fixed priority"
        );
        assert_eq!(Compositor::unique_endpoint(std::iter::empty()), None);
        assert_eq!(
            Compositor::resolve_desktop_and_endpoint(Compositor::Gnome, Some(Compositor::Sway)),
            Compositor::Unknown,
            "a reachable parent-compositor socket must not override conflicting desktop evidence"
        );
        assert_eq!(
            Compositor::resolve_desktop_and_endpoint(Compositor::Unknown, Some(Compositor::Sway)),
            Compositor::Sway
        );
        assert_eq!(
            Compositor::resolve_desktop_and_endpoint(Compositor::Sway, None),
            Compositor::Unknown,
            "IPC-backed layout providers require a validated current endpoint"
        );
    }

    #[test]
    fn labwc_pid_marker_requires_a_live_labwc_process() {
        use std::ffi::OsStr;
        let labwc = |_| Some("labwc\n".to_owned());
        let display = || Some(123);

        assert_eq!(
            labwc_endpoint(
                Some(OsStr::new("123")),
                |pid| {
                    assert_eq!(pid, 123);
                    Some("labwc\n".into())
                },
                display
            ),
            LabwcEndpoint::OwnsDisplay
        );
        for value in [None, Some("not-a-pid"), Some("0")] {
            assert_eq!(
                labwc_endpoint(value.map(OsStr::new), labwc, display),
                LabwcEndpoint::Absent
            );
        }
        assert_eq!(
            labwc_endpoint(
                Some(OsStr::new("123")),
                |_| Some("hyprland\n".into()),
                display
            ),
            LabwcEndpoint::Absent
        );
        assert_eq!(
            labwc_endpoint(Some(OsStr::new("123")), |_| None, display),
            LabwcEndpoint::Absent
        );
    }

    #[test]
    fn an_inherited_labwc_pid_does_not_claim_a_nested_display() {
        use std::ffi::OsStr;
        let labwc = |_| Some("labwc\n".to_owned());
        // The parent labwc is alive, but this display is served by the
        // nested compositor, or its owner could not be asked.
        for display in [Some(456), None] {
            assert_eq!(
                labwc_endpoint(Some(OsStr::new("123")), labwc, || display),
                LabwcEndpoint::Unverified
            );
        }
    }

    #[test]
    fn a_bus_compositor_counts_only_if_it_serves_this_display() {
        use SessionResolution::*;
        let none = || None;
        assert_eq!(
            resolve_from_bus_owners(Some(7), || Some(7), none),
            Resolved(Compositor::KdePlasma)
        );
        assert_eq!(
            resolve_from_bus_owners(Some(7), none, || Some(7)),
            Resolved(Compositor::Gnome)
        );
        // KWin answers first, but it is the parent session's.
        assert_eq!(
            resolve_from_bus_owners(Some(7), || Some(3), || Some(4)),
            MissingMetadata
        );
        assert_eq!(
            resolve_from_bus_owners(Some(7), none, none),
            MissingMetadata
        );
        assert_eq!(
            resolve_from_bus_owners(None, || panic!("not asked"), || panic!("not asked")),
            Unverified
        );
    }

    #[test]
    fn an_endpoint_is_refused_only_on_contrary_evidence() {
        let me = std::process::id();
        let parent = display::parent_pid(me).expect("a parent");
        // Served by the display's process, or by its child (KWin's wrapper).
        assert!(!endpoint_is_foreign(Some(me), Some(me)));
        assert!(!endpoint_is_foreign(Some(parent), Some(me)));
        // Another process: an inherited parent session's endpoint.
        assert!(endpoint_is_foreign(Some(me), Some(parent)));
        // Unknown on either side is no evidence.
        assert!(!endpoint_is_foreign(None, Some(me)));
        assert!(!endpoint_is_foreign(Some(me), None));
        // The bus fallback accepts KWin as the display server's child.
        assert_eq!(
            resolve_from_bus_owners(Some(parent), || Some(me), || None),
            SessionResolution::Resolved(Compositor::KdePlasma)
        );
    }

    #[test]
    fn only_compositor_metadata_counts_as_naming_one() {
        let var = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).into())
            }
        };
        assert!(names_no_compositor(var(&[(
            "WAYLAND_DISPLAY",
            "wayland-0"
        )])));
        assert!(names_no_compositor(var(&[("XDG_CURRENT_DESKTOP", "")])));
        assert!(!names_no_compositor(var(&[("XDG_CURRENT_DESKTOP", "KDE")])));
        assert!(!names_no_compositor(var(&[("LABWC_PID", "1")])));
        assert!(!names_no_compositor(var(&[("NIRI_SOCKET", "x")])));
        assert!(!names_no_compositor(var(&[(
            "HYPRLAND_INSTANCE_SIGNATURE",
            "x"
        )])));
    }
}
