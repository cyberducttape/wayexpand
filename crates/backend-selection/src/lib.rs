//! Shared capability probing, backend resolution, and operator explanation.
//!
//! The daemon and CLI must ask this library the same question: given the
//! current session and any explicit overrides, what source/backend pair can
//! WayExpand actually start? Keeping probing, policy, and explanation here
//! prevents the user-facing answer from drifting away from daemon behavior.

use std::{env, fmt, fs, path::PathBuf};
use tracing::{debug, warn};
use wayexpand_backend_cosmic_window::CosmicWindowTracker;
use wayexpand_backend_evdev::{keyboard_access, KeyboardAccess};
use wayexpand_backend_gnome_window::GnomeWindowTracker;
use wayexpand_backend_input_method::InputMethodSource;
use wayexpand_backend_ipc_window::{HyprlandWindowTracker, NiriWindowTracker, SwayWindowTracker};
use wayexpand_backend_kwin_window::KwinWindowTracker;
use wayexpand_backend_toplevel_window::ToplevelWindowTracker;
use wayexpand_backend_wlroots::WlrootsInjector;
use wayexpand_backend_x11::X11WindowTracker;

mod routes;

#[cfg(test)]
use routes::{catalog_for_tests, route_rank};
pub use routes::{
    desktop_integration_profile, desktop_integration_profiles, evdev_setup_allowed_with_output,
    injection_status_label, input_method_pass_through_backend, plan_routes,
    recommended_mode_description, recommended_route, resolve_route, route_allowed_by_policy,
    route_allowed_by_policy_in, route_contract_by_id, route_contract_for, route_id_for,
    setup_backend_allowed, setup_backend_allowed_for_session, setup_backend_allowed_in,
    AssessmentEvidence, BackendAssessment, BackendLimitation, DesktopIntegrationProfile,
    IbusReadiness, PlannedRoute, PortalAuthorization, PortalProgress, RecommendedRoute,
    ResolvedRoute, RouteBackend, RouteContract, RoutePlan, RouteStanding, SensitiveFieldSupport,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectorBackend {
    None,
    Libei,
    Wlroots,
    Uinput,
    /// The X server's XTEST extension, in an X11 session.
    Xtest,
}

impl InjectorBackend {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Libei => "libei",
            Self::Wlroots => "wlroots",
            Self::Uinput => "uinput",
            Self::Xtest => "xtest",
        }
    }
}

/// A source/output combination that the daemon can actually start.
///
/// Input-method-v2 is deliberately its own variant because it captures and
/// injects text through the same protocol object. It cannot be combined with
/// a separate output injector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedBackendPair {
    InputMethod,
    Evdev(InjectorBackend),
    Stdin(InjectorBackend),
}

impl ResolvedBackendPair {
    pub fn source(self) -> &'static str {
        match self {
            Self::InputMethod => "input-method",
            Self::Evdev(_) => "evdev",
            Self::Stdin(_) => "stdin",
        }
    }

    pub fn backend(self) -> &'static str {
        match self {
            Self::InputMethod => "none",
            Self::Evdev(backend) | Self::Stdin(backend) => backend.name(),
        }
    }

    fn capture_label(self) -> &'static str {
        match self {
            Self::InputMethod => "input-method-v2",
            Self::Evdev(_) => "evdev",
            Self::Stdin(_) => "stdin",
        }
    }

    fn injection_label(self) -> &'static str {
        match self {
            Self::InputMethod => "input-method-v2",
            Self::Evdev(backend) | Self::Stdin(backend) => backend.name(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendSelectionError {
    UnknownSource(String),
    UnknownBackend(String),
    Incompatible { source: String, backend: String },
    UnavailableSource { source: String, detail: String },
}

impl fmt::Display for BackendSelectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSource(source) => write!(
                formatter,
                "unknown source {source:?}; expected stdin, input-method, or evdev"
            ),
            Self::UnknownBackend(backend) => write!(
                formatter,
                "unknown backend {backend:?}; expected none, wlroots, libei, uinput, or xtest"
            ),
            Self::Incompatible { source, backend } => write!(
                formatter,
                "source {source:?} cannot be combined with output backend {backend:?}"
            ),
            Self::UnavailableSource { source, detail } => {
                write!(
                    formatter,
                    "requested source {source:?} is unavailable: {detail}"
                )
            }
        }
    }
}

impl std::error::Error for BackendSelectionError {}

#[derive(Debug, Clone)]
pub struct BackendSelection {
    pub pair: ResolvedBackendPair,
    /// Why this selection was made (for logging and operator explanation).
    pub reason: String,
    /// The capabilities used by the resolver.
    pub capabilities: Capabilities,
}

/// Probed capabilities for the current session.
#[derive(Debug, Clone, Default)]
pub struct Capabilities {
    pub has_input_method_v2: bool,
    pub has_virtual_keyboard: bool,
    pub has_direct_libei_socket: bool,
    pub has_dev_input: bool,
    pub has_uinput: bool,
    pub uinput_seat_supported: bool,
    pub has_keyboard_layout_provider: bool,
    /// A selected-seat keyboard is confirmed but its /dev/input node denies
    /// access; setup may offer an explicit permission step but never enables
    /// capture automatically.
    pub dev_input_permission_required: bool,
    /// An inaccessible input node could not be classified by available
    /// keyboard or seat metadata. Do not recommend a permission change.
    pub dev_input_detection_incomplete: bool,
    /// Some selected-seat keyboards are readable while at least one other
    /// confirmed keyboard denies access. `has_dev_input` stays true; typing
    /// on the denied keyboard never expands.
    pub dev_input_partially_denied: bool,
    /// Some selected-seat keyboards are readable while an inaccessible input
    /// node could not be classified; it may be a keyboard that never expands.
    pub dev_input_partially_unverified: bool,
    pub has_window_tracker: bool,
    /// X11 XTEST/XKEYBOARD output and active layout have been probed.
    pub has_x11_output: bool,
    pub compositor: Compositor,
}

/// Best-effort compositor classification used in the shared explanation.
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
}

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

/// Whether the operator explicitly configured a static, single-layout XKB
/// fallback for raw capture. Runtime compilation and the one-group check are
/// performed by the daemon before it publishes a usable snapshot.
pub fn configured_xkb_fallback_requested() -> bool {
    env::var("WAYEXPAND_XKB_FALLBACK_LAYOUT")
        .ok()
        .is_some_and(|layout| xkb_fallback_layout_name_is_valid(&layout))
}

pub fn xkb_fallback_layout_name_is_valid(layout: &str) -> bool {
    !layout.is_empty()
        && layout.len() <= 64
        && layout
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-+".contains(&byte))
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
            Self::KdePlasma | Self::Sway | Self::Hyprland | Self::Gnome | Self::X11
        )
    }

    pub fn detect() -> Self {
        // A live compositor IPC endpoint is stronger evidence than a desktop
        // label, which may be inherited by nested sessions. Keep the probes
        // bounded and side-effect free, then use the exact same result for
        // layout-provider selection and route planning.
        let labwc_valid = env::var_os("LABWC_PID").is_some_and(|pid| {
            labwc_pid_value_is_valid(&pid, |pid| {
                fs::read_to_string(format!("/proc/{pid}/comm")).ok()
            })
        });
        let miracle_socket = env::var_os("MIRACLESOCK").map(PathBuf::from);
        let miracle_valid = miracle_socket
            .as_deref()
            .is_some_and(|socket| SwayWindowTracker::probe_at(socket).is_ok());
        let hyprland_valid = env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
            && WindowTrackerKind::Hyprland.probe().is_ok();
        let sway_socket = env::var_os("SWAYSOCK").map(PathBuf::from);
        let sway_is_miracle_alias = match (&sway_socket, &miracle_socket) {
            (Some(sway), Some(miracle)) => sway == miracle,
            _ => false,
        };
        let sway_valid = !sway_is_miracle_alias
            && sway_socket.is_some()
            && WindowTrackerKind::Sway.probe().is_ok();
        let niri_valid =
            env::var_os("NIRI_SOCKET").is_some() && WindowTrackerKind::Niri.probe().is_ok();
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
            return Self::Unknown;
        }
        let endpoint = Self::unique_endpoint(endpoints.iter().copied());
        if endpoint == Some(Self::Labwc) {
            // labwc is also used underneath desktops whose XDG_CURRENT_DESKTOP
            // names GNOME, Budgie, or Xfce. Its validated PID is the stronger
            // session marker in that case.
            return Self::Labwc;
        }
        Self::resolve_desktop_and_endpoint(desktop, endpoint)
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
            let desktop_lower = desktop.to_lowercase();
            let desktop_names = desktop_lower
                .split([':', ';'])
                .map(str::trim)
                .collect::<Vec<_>>();
            if desktop_names
                .iter()
                .any(|name| matches!(*name, "kde" | "plasma"))
            {
                return Self::KdePlasma;
            }
            if desktop_names.contains(&"gnome") {
                return Self::Gnome;
            }
            if desktop_names.contains(&"cosmic") {
                return Self::Cosmic;
            }
            if desktop_names.contains(&"niri") {
                return Self::Niri;
            }
            if desktop_names.contains(&"labwc") {
                return Self::Labwc;
            }
            // Wayfire sets "wayfire" when nothing else has; its session file
            // says "Wayfire:wlroots", and older Raspberry Pi OS releases use
            // "LXDE-pi-wayfire".
            if desktop_names
                .iter()
                .any(|name| matches!(*name, "wayfire" | "lxde-pi-wayfire"))
            {
                return Self::Wayfire;
            }
            if desktop_names
                .iter()
                .any(|name| name == &"hyprland" || name == &"hypr")
            {
                return Self::Hyprland;
            }
            if desktop_names.contains(&"river") {
                return Self::River;
            }
            if desktop_names.contains(&"sway") {
                return Self::Sway;
            }
            // miracle-wm's session says "mir:miracle-wm" (its desktop file
            // "miracle-wm;mir"). Whole names only: "mir" is part of other
            // words.
            if desktop_names
                .iter()
                .any(|name| matches!(*name, "mir" | "miracle-wm"))
            {
                return Self::Mir;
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

fn labwc_pid_value_is_valid(
    value: &std::ffi::OsStr,
    read_comm: impl FnOnce(u32) -> Option<String>,
) -> bool {
    value
        .to_str()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|pid| *pid > 0)
        .and_then(read_comm)
        .is_some_and(|comm| comm.trim() == "labwc")
}

/// Whether input-method-v2 passes unsupported keys through a virtual keyboard
/// on its own Wayland connection instead of libei. Known compositor families
/// use this when no direct EIS socket is configured. River and unknown
/// compositors require `WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH=1`; Mir remains
/// excluded because its input-method grab can include the same client's
/// synthetic keys.
pub fn input_method_uses_virtual_keyboard_pass_through(
    compositor: Compositor,
    has_direct_libei_socket: bool,
) -> bool {
    input_method_uses_virtual_keyboard_pass_through_with_opt_in(
        compositor,
        has_direct_libei_socket,
        env::var("WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH")
            .ok()
            .as_deref()
            .is_some_and(experimental_vk_passthrough_value),
    )
}

fn experimental_vk_passthrough_value(value: &str) -> bool {
    matches!(value, "1" | "true" | "yes")
}

/// Resolve the input-method pass-through transport with an explicit
/// acknowledgement for unverified compositor behavior. Capability probing
/// must still confirm the virtual-keyboard protocol before this route starts.
pub fn input_method_uses_virtual_keyboard_pass_through_with_opt_in(
    compositor: Compositor,
    has_direct_libei_socket: bool,
    experimental_unknown_opt_in: bool,
) -> bool {
    !has_direct_libei_socket
        && (matches!(
            compositor,
            Compositor::Sway
                | Compositor::Hyprland
                | Compositor::Cosmic
                | Compositor::Niri
                | Compositor::Labwc
                | Compositor::Wayfire
        ) || (experimental_unknown_opt_in
            && matches!(compositor, Compositor::River | Compositor::Unknown)))
}

/// The output paired with raw evdev capture when none is named. X11 uses
/// XTEST; an explicitly discovered EIS socket prefers libei; otherwise any
/// advertised virtual-keyboard protocol can serve raw evdev capture. This
/// protocol choice is independent of the stricter input-method pass-through
/// policy below.
pub fn default_evdev_output(capabilities: &Capabilities) -> InjectorBackend {
    if capabilities.compositor == Compositor::X11 {
        InjectorBackend::Xtest
    } else if capabilities.has_direct_libei_socket {
        InjectorBackend::Libei
    // Raw evdev capture is independent of an input-method keyboard grab.
    // Same-client virtual-keyboard feedback is a concern only when the
    // input-method itself owns the grab; evdev observes physical devices.
    } else if capabilities.has_virtual_keyboard {
        InjectorBackend::Wlroots
    } else {
        InjectorBackend::Libei
    }
}

/// Resolve the injector paired with evdev through the same selector used by
/// daemon startup, including an explicit backend override when one is set.
pub fn resolve_evdev_output(
    capabilities: &Capabilities,
    requested_backend: Option<&str>,
) -> Result<InjectorBackend, BackendSelectionError> {
    let selection = select_backend(capabilities, Some("evdev"), requested_backend)?;
    match selection.pair {
        ResolvedBackendPair::Evdev(backend) => Ok(backend),
        _ => Err(BackendSelectionError::Incompatible {
            source: "evdev".into(),
            backend: requested_backend.unwrap_or("none").into(),
        }),
    }
}

/// Whether runtime can obtain a keyboard layout for evdev, either from a
/// known live provider or an explicitly configured static fallback.
pub fn raw_evdev_layout_available(
    compositor: Compositor,
    configured_layout_fallback: bool,
) -> bool {
    matches!(
        compositor,
        Compositor::KdePlasma
            | Compositor::Gnome
            | Compositor::Sway
            | Compositor::Hyprland
            | Compositor::X11
    ) || configured_layout_fallback
}

/// Probe for actual capabilities available in the session.
pub fn probe_capabilities() -> Capabilities {
    let is_wayland =
        env::var_os("WAYLAND_DISPLAY").is_some() || env::var_os("WAYLAND_SOCKET").is_some();
    let keyboard_access = keyboard_access();
    let has_dev_input = keyboard_access.has_readable_keyboard();
    let dev_input_partially_denied = keyboard_access == KeyboardAccess::PartiallyAvailable;
    let dev_input_partially_unverified = keyboard_access == KeyboardAccess::PartiallyUnverified;
    let has_uinput = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .is_ok();
    let dev_input_permission_required = keyboard_access == KeyboardAccess::PermissionRequired;
    let dev_input_detection_incomplete = keyboard_access == KeyboardAccess::DetectionIncomplete;
    let has_input_method_v2 = is_wayland && InputMethodSource::probe().is_ok();
    let has_virtual_keyboard = is_wayland && WlrootsInjector::probe().is_ok();
    // Portal probing would show a consent dialog. An existing direct EIS
    // socket is safe to recognize; portal availability remains an explicit
    // startup decision and is reported by doctor.
    let has_direct_libei_socket = wayexpand_core::direct_libei_socket_discovered();
    let compositor = Compositor::detect();
    // Focused-window tracking needs a desktop-specific bridge: KWin's
    // scripting interface on Plasma, the WayExpand GNOME Shell extension on
    // GNOME, the compositor IPC socket on Sway and Hyprland. All probes are bounded and side-effect free, so the CLI and
    // the daemon report the same capability.
    let has_window_tracker =
        WindowTrackerKind::for_compositor(compositor).is_some_and(|kind| kind.probe().is_ok());
    let has_x11_output =
        compositor == Compositor::X11 && wayexpand_backend_x11::probe_output().is_ok();
    let capabilities = Capabilities {
        has_input_method_v2,
        has_virtual_keyboard,
        has_direct_libei_socket,
        has_dev_input,
        has_uinput,
        uinput_seat_supported: wayexpand_backend_evdev::uinput_output_seat_supported(),
        has_keyboard_layout_provider: compositor.has_keyboard_layout_provider(),
        dev_input_permission_required,
        dev_input_detection_incomplete,
        dev_input_partially_denied,
        dev_input_partially_unverified,
        has_window_tracker,
        has_x11_output,
        compositor,
    };
    debug!(?capabilities, "probed backend capabilities");
    capabilities
}

/// Pure policy: select a compatible source/backend pair from capabilities.
pub fn select_backend(
    capabilities: &Capabilities,
    explicit_source: Option<&str>,
    explicit_backend: Option<&str>,
) -> Result<BackendSelection, BackendSelectionError> {
    let pair = if let (Some(source), Some(backend)) = (explicit_source, explicit_backend) {
        match source {
            "input-method" if backend == "none" && capabilities.has_input_method_v2 => {
                ResolvedBackendPair::InputMethod
            }
            "input-method" if backend == "none" => {
                return Err(BackendSelectionError::UnavailableSource {
                    source: "input-method".into(),
                    detail: "input-method-v2 manager and seat probe failed".into(),
                })
            }
            "input-method" => {
                return Err(BackendSelectionError::Incompatible {
                    source: source.to_string(),
                    backend: backend.to_string(),
                })
            }
            "evdev" => {
                let backend = parse_backend(backend)?;
                if capabilities.has_dev_input {
                    return Ok(BackendSelection {
                        pair: ResolvedBackendPair::Evdev(backend),
                        reason: "explicit evdev source requested".into(),
                        capabilities: capabilities.clone(),
                    });
                }
                return Err(BackendSelectionError::UnavailableSource {
                    source: "evdev".into(),
                    detail: "/dev/input has no readable keyboard devices".into(),
                });
            }
            "stdin" => ResolvedBackendPair::Stdin(parse_backend(backend)?),
            other => return Err(BackendSelectionError::UnknownSource(other.to_string())),
        }
    } else if let Some(source) = explicit_source {
        match source {
            "input-method" if capabilities.has_input_method_v2 => ResolvedBackendPair::InputMethod,
            "input-method" => {
                return Err(BackendSelectionError::UnavailableSource {
                    source: "input-method".into(),
                    detail: "input-method-v2 manager and seat probe failed".into(),
                });
            }
            "evdev" if capabilities.has_dev_input => {
                ResolvedBackendPair::Evdev(default_evdev_output(capabilities))
            }
            "evdev" => {
                return Err(BackendSelectionError::UnavailableSource {
                    source: "evdev".into(),
                    detail: "/dev/input has no readable keyboard devices".into(),
                });
            }
            "stdin" => ResolvedBackendPair::Stdin(InjectorBackend::Libei),
            other => return Err(BackendSelectionError::UnknownSource(other.to_string())),
        }
    } else if let Some(backend) = explicit_backend {
        let backend = parse_backend(backend)?;
        match backend {
            InjectorBackend::None => ResolvedBackendPair::Stdin(InjectorBackend::None),
            // Choosing an output backend does not acknowledge global raw
            // keyboard capture. Keep the complementary source on stdin
            // unless the user explicitly requested --source=evdev.
            InjectorBackend::Libei
            | InjectorBackend::Wlroots
            | InjectorBackend::Uinput
            | InjectorBackend::Xtest => ResolvedBackendPair::Stdin(backend),
        }
    } else {
        if capabilities.has_dev_input {
            warn!(
                "stdin-only mode: keyboard input is NOT being monitored. \
                To capture keyboard, run with --source=evdev or --source=input-method. \
                Readable evdev devices detected but not used without explicit request."
            );
        } else if capabilities.has_input_method_v2 {
            warn!(
                "stdin-only mode: keyboard input is NOT being monitored. \
                To enable text expansion, run with --source=input-method. \
                No /dev/input devices readable in this session."
            );
        } else {
            warn!(
                "stdin-only mode: keyboard input is NOT being monitored. \
                Text expansion must be triggered via stdin or --pipe. \
                Run `wayexpand doctor` to see available input methods."
            );
        }
        ResolvedBackendPair::Stdin(InjectorBackend::Libei)
    };

    let reason = selection_reason(capabilities, pair, explicit_source, explicit_backend);
    Ok(BackendSelection {
        pair,
        reason,
        capabilities: capabilities.clone(),
    })
}

fn selection_reason(
    capabilities: &Capabilities,
    pair: ResolvedBackendPair,
    explicit_source: Option<&str>,
    explicit_backend: Option<&str>,
) -> String {
    if explicit_source.is_some() && explicit_backend.is_some() {
        return "user-specified source and backend".to_string();
    }
    if let Some(source) = explicit_source {
        if source == "evdev" && !capabilities.has_dev_input {
            return "evdev requested but /dev/input not readable; using stdin instead".to_string();
        }
        return format!("user-specified source: {source}");
    }
    if let Some(backend) = explicit_backend {
        return format!(
            "user-specified backend: {backend}; stdin remains the source unless --source=evdev is also specified"
        );
    }
    match pair {
        ResolvedBackendPair::Stdin(InjectorBackend::Libei) => {
            let availability = if capabilities.has_dev_input {
                "readable evdev is available but disabled by default; use --source=evdev to acknowledge global keyboard capture"
            } else {
                "no readable evdev device is available"
            };
            format!("conservative default: stdin + libei ({availability})")
        }
        _ => format!("selected {} + {}", pair.source(), pair.backend()),
    }
}

fn parse_backend(backend: &str) -> Result<InjectorBackend, BackendSelectionError> {
    match backend {
        "none" => Ok(InjectorBackend::None),
        "libei" => Ok(InjectorBackend::Libei),
        "wlroots" => Ok(InjectorBackend::Wlroots),
        "uinput" => Ok(InjectorBackend::Uinput),
        "xtest" => Ok(InjectorBackend::Xtest),
        other => Err(BackendSelectionError::UnknownBackend(other.to_string())),
    }
}

/// Resolve automatic and explicit selection using live session capabilities.
pub fn auto_select(
    explicit_source: Option<&str>,
    explicit_backend: Option<&str>,
) -> Result<BackendSelection, BackendSelectionError> {
    let capabilities = probe_capabilities();
    select_backend(&capabilities, explicit_source, explicit_backend)
}

/// Render the same selection result used by the daemon for operators.
pub fn explain_auto_selection() -> Result<String, BackendSelectionError> {
    let selection = auto_select(None, None)?;
    Ok(selection.explanation())
}

impl BackendSelection {
    pub fn explanation(&self) -> String {
        let capabilities = &self.capabilities;
        let tracking = if capabilities.has_window_tracker {
            WindowTrackerKind::for_compositor(capabilities.compositor)
                .map_or("none", WindowTrackerKind::label)
        } else {
            "none"
        };
        let desktop = capabilities.compositor.name();
        let mut output = String::new();
        use fmt::Write as _;
        writeln!(output, "Selected:").unwrap();
        writeln!(output, "  capture: {}", self.pair.capture_label()).unwrap();
        writeln!(output, "  injection: {}", self.pair.injection_label()).unwrap();
        writeln!(output, "  window tracking: {tracking}").unwrap();
        writeln!(output, "\nReason:").unwrap();
        writeln!(output, "  {}", self.reason).unwrap();
        writeln!(output, "  compositor: {desktop}").unwrap();
        writeln!(
            output,
            "  /dev/input readable: {}",
            if capabilities.has_dev_input {
                "yes"
            } else {
                "no"
            }
        )
        .unwrap();
        if capabilities.has_dev_input && self.pair.source() != "evdev" {
            writeln!(
                output,
                "  evdev automatic use: disabled; pass --source=evdev to acknowledge global keyboard capture"
            )
            .unwrap();
        }
        writeln!(
            output,
            "  direct LIBEI_SOCKET: {}",
            if capabilities.has_direct_libei_socket {
                "yes"
            } else {
                "no"
            }
        )
        .unwrap();
        writeln!(output, "\nSecurity tradeoffs:").unwrap();
        match self.pair {
            ResolvedBackendPair::Evdev(_) => {
                writeln!(output, "  password-field detection unavailable with evdev").unwrap();
                writeln!(
                    output,
                    "  global keyboard visibility requires explicit input permissions"
                )
                .unwrap();
            }
            ResolvedBackendPair::InputMethod => {
                writeln!(
                    output,
                    "  experimental opt-in only: key pass-through (libei or the compositor's virtual keyboard) exists but still requires compositor certification"
                )
                .unwrap();
                writeln!(
                    output,
                    "  keyboard fidelity remains unvalidated for modifiers, repeats, and shortcuts"
                )
                .unwrap();
            }
            ResolvedBackendPair::Stdin(_) => {
                writeln!(output, "  no automatic input path is selected").unwrap();
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_allowed(policy: &wayexpand_core::OrganizationPolicy, backend: &str) -> bool {
        // Setup policy tests describe an explicit, capability-complete GNOME
        // session. Do not query the CI runner's real keyboard devices here.
        let session = capabilities(true, true, false);
        setup_backend_allowed_for_session(policy, backend, &session, None)
    }

    fn capabilities(
        has_input_method_v2: bool,
        has_dev_input: bool,
        has_direct_libei_socket: bool,
    ) -> Capabilities {
        Capabilities {
            has_input_method_v2,
            has_virtual_keyboard: true,
            has_direct_libei_socket,
            has_dev_input,
            has_uinput: false,
            uinput_seat_supported: true,
            has_keyboard_layout_provider: true,
            dev_input_permission_required: false,
            dev_input_detection_incomplete: false,
            dev_input_partially_denied: false,
            dev_input_partially_unverified: false,
            has_window_tracker: false,
            has_x11_output: false,
            compositor: Compositor::Gnome,
        }
    }

    #[test]
    fn automatic_resolution_does_not_enable_raw_evdev() {
        let selection = select_backend(&capabilities(true, true, false), None, None).unwrap();
        assert_eq!(
            selection.pair,
            ResolvedBackendPair::Stdin(InjectorBackend::Libei)
        );
        assert!(selection.reason.contains("disabled by default"));
        assert!(selection.explanation().contains("capture: stdin"));
        assert!(selection.explanation().contains("injection: libei"));
        assert!(selection
            .explanation()
            .contains("evdev automatic use: disabled"));
    }

    #[test]
    fn input_method_remains_available_as_an_explicit_opt_in() {
        let selection =
            select_backend(&capabilities(true, true, false), Some("input-method"), None).unwrap();
        assert_eq!(selection.pair, ResolvedBackendPair::InputMethod);
        assert!(selection.explanation().contains("experimental opt-in only"));
    }

    #[test]
    fn explicit_input_method_fails_closed_when_probe_is_unavailable() {
        let result = select_backend(
            &capabilities(false, true, false),
            Some("input-method"),
            None,
        );
        assert!(matches!(
            result,
            Err(BackendSelectionError::UnavailableSource { source, .. })
                if source == "input-method"
        ));

        let result = select_backend(
            &capabilities(false, true, false),
            Some("input-method"),
            Some("none"),
        );
        assert!(matches!(
            result,
            Err(BackendSelectionError::UnavailableSource { source, .. })
                if source == "input-method"
        ));
    }

    #[test]
    fn automatic_fallback_also_avoids_input_method_without_evdev() {
        let selection = select_backend(&capabilities(true, false, false), None, None).unwrap();
        assert_eq!(
            selection.pair,
            ResolvedBackendPair::Stdin(InjectorBackend::Libei)
        );
        assert!(selection.reason.contains("no readable evdev device"));
    }

    #[test]
    fn explicit_injector_does_not_imply_raw_capture() {
        let result = select_backend(&capabilities(true, true, false), None, Some("libei")).unwrap();
        assert_eq!(
            result.pair,
            ResolvedBackendPair::Stdin(InjectorBackend::Libei)
        );
        assert!(result.reason.contains("--source=evdev"));
    }

    #[test]
    fn input_method_cannot_be_combined_with_an_output_backend() {
        let result = select_backend(
            &Capabilities::default(),
            Some("input-method"),
            Some("libei"),
        );
        assert!(matches!(
            result,
            Err(BackendSelectionError::Incompatible { .. })
        ));
    }

    #[test]
    fn evdev_without_a_named_output_uses_the_compositors_keyboard_path() {
        let mut sway = capabilities(false, true, false);
        sway.compositor = Compositor::Sway;
        assert_eq!(
            select_backend(&sway, Some("evdev"), None).unwrap().pair,
            ResolvedBackendPair::Evdev(InjectorBackend::Wlroots)
        );
        // A discovered EIS socket keeps libei.
        sway.has_direct_libei_socket = true;
        assert_eq!(
            select_backend(&sway, Some("evdev"), None).unwrap().pair,
            ResolvedBackendPair::Evdev(InjectorBackend::Libei)
        );
        let mut hyprland_without_keyboard = capabilities(false, true, false);
        hyprland_without_keyboard.compositor = Compositor::Hyprland;
        hyprland_without_keyboard.has_virtual_keyboard = false;
        assert_eq!(
            select_backend(&hyprland_without_keyboard, Some("evdev"), None)
                .unwrap()
                .pair,
            ResolvedBackendPair::Evdev(InjectorBackend::Libei)
        );
        let mut kde = capabilities(false, true, false);
        kde.compositor = Compositor::KdePlasma;
        assert_eq!(
            select_backend(&kde, Some("evdev"), None).unwrap().pair,
            ResolvedBackendPair::Evdev(InjectorBackend::Wlroots)
        );
    }

    #[test]
    fn explicit_and_partial_requests_are_resolved_once() {
        assert_eq!(
            select_backend(&capabilities(false, true, false), Some("evdev"), None)
                .unwrap()
                .pair,
            ResolvedBackendPair::Evdev(InjectorBackend::Wlroots)
        );
        assert_eq!(
            select_backend(&capabilities(false, true, false), None, Some("wlroots"))
                .unwrap()
                .pair,
            ResolvedBackendPair::Stdin(InjectorBackend::Wlroots)
        );
    }

    #[test]
    fn explicit_evdev_fails_closed_when_devices_are_unreadable() {
        let result = select_backend(&capabilities(false, false, false), Some("evdev"), None);
        assert!(matches!(
            result,
            Err(BackendSelectionError::UnavailableSource { source, .. }) if source == "evdev"
        ));
        let result = select_backend(
            &capabilities(false, false, false),
            Some("evdev"),
            Some("libei"),
        );
        assert!(matches!(
            result,
            Err(BackendSelectionError::UnavailableSource { source, .. }) if source == "evdev"
        ));
    }

    #[test]
    fn fallback_selection_is_explained_by_the_shared_result() {
        let selection = select_backend(&capabilities(false, false, false), None, None).unwrap();
        assert_eq!(
            selection.pair,
            ResolvedBackendPair::Stdin(InjectorBackend::Libei)
        );
        assert!(selection.explanation().contains("conservative default"));
    }

    fn allow_all(_: &RouteContract) -> bool {
        true
    }

    #[test]
    fn configured_static_layout_requires_one_explicit_xkb_name() {
        assert!(xkb_fallback_layout_name_is_valid("de"));
        assert!(xkb_fallback_layout_name_is_valid("us+intl"));
        assert!(!xkb_fallback_layout_name_is_valid(""));
        assert!(!xkb_fallback_layout_name_is_valid("us,de"));
        assert!(!xkb_fallback_layout_name_is_valid("../../us"));
    }

    #[test]
    fn experimental_virtual_keyboard_opt_in_requires_an_explicit_true_value() {
        assert!(experimental_vk_passthrough_value("1"));
        assert!(experimental_vk_passthrough_value("true"));
        assert!(experimental_vk_passthrough_value("yes"));
        assert!(!experimental_vk_passthrough_value("0"));
        assert!(!experimental_vk_passthrough_value("TRUE"));
        assert!(!experimental_vk_passthrough_value(""));
    }

    #[test]
    fn recommended_route_is_shared_and_policy_aware() {
        // IBus only (no input-method-v2).
        let capabilities = capabilities(false, true, true);
        assert_eq!(
            recommended_route(&capabilities, true, allow_all).map(RecommendedRoute::id),
            Some("ibus")
        );
        assert_eq!(
            recommended_route(&capabilities, true, |route| route.id != "ibus"),
            None
        );
        assert_eq!(recommended_route(&capabilities, false, allow_all), None);
    }

    #[test]
    fn raw_keyboard_permission_is_provisionable_but_never_implicitly_ready() {
        let mut capabilities = capabilities(false, false, false);
        capabilities.compositor = Compositor::KdePlasma;
        capabilities.dev_input_permission_required = true;
        let plan = plan_routes(&capabilities, true, allow_all);
        let raw = plan
            .routes
            .iter()
            .find(|route| route.contract.id == "kde-evdev-libei")
            .expect("KDE raw route is catalogued");
        assert_eq!(raw.standing, RouteStanding::RequiresConsent);
        assert!(raw.reason.contains("permission"));
        assert_eq!(raw.assessment.supported, AssessmentEvidence::RequiresAction);
        assert!(raw.assessment.requires_user_action);
        assert_ne!(
            plan.recommended().map(RecommendedRoute::id),
            Some("kde-evdev-libei")
        );
    }

    #[test]
    fn experimental_input_method_outranks_experimental_ibus_when_pass_through_exists() {
        let capabilities = capabilities(true, false, true);
        let plan = plan_routes(&capabilities, true, allow_all);
        assert_eq!(
            plan.recommended().map(RecommendedRoute::id),
            Some("input-method-v2")
        );
        let ibus = plan
            .routes
            .iter()
            .find(|route| route.contract.id == "ibus")
            .unwrap();
        assert_eq!(ibus.standing, RouteStanding::Available);
        // Policy can still steer the recommendation back to IBus.
        assert_eq!(
            recommended_route(&capabilities, true, |route| route.id != "input-method-v2")
                .map(RecommendedRoute::id),
            Some("ibus")
        );
    }

    #[test]
    fn input_method_needs_a_key_pass_through_path() {
        let standing = |capabilities: &Capabilities| {
            plan_routes(capabilities, true, allow_all)
                .routes
                .iter()
                .find(|route| route.contract.id == "input-method-v2")
                .unwrap()
                .standing
        };
        // No EIS socket and no same-client virtual-keyboard path (river).
        let mut river = capabilities(true, false, false);
        river.compositor = Compositor::River;
        let plan = plan_routes(&river, true, allow_all);
        assert_eq!(plan.recommended().map(RecommendedRoute::id), Some("ibus"));
        assert_eq!(standing(&river), RouteStanding::Unavailable);

        assert!(input_method_uses_virtual_keyboard_pass_through_with_opt_in(
            Compositor::River,
            false,
            true,
        ));
        assert!(input_method_uses_virtual_keyboard_pass_through_with_opt_in(
            Compositor::Unknown,
            false,
            true,
        ));
        assert!(
            !input_method_uses_virtual_keyboard_pass_through_with_opt_in(
                Compositor::Mir,
                false,
                true,
            )
        );
        assert!(
            !input_method_uses_virtual_keyboard_pass_through_with_opt_in(
                Compositor::Unknown,
                true,
                true,
            )
        );

        // Sway, Hyprland, COSMIC and niri pass keys through the input
        // method's own virtual keyboard, which needs that protocol.
        for compositor in [
            Compositor::Sway,
            Compositor::Hyprland,
            Compositor::Cosmic,
            Compositor::Niri,
            Compositor::Labwc,
            Compositor::Wayfire,
        ] {
            let mut wlroots = capabilities(true, false, false);
            wlroots.compositor = compositor;
            assert_ne!(standing(&wlroots), RouteStanding::Unavailable);
            wlroots.has_virtual_keyboard = false;
            assert_eq!(standing(&wlroots), RouteStanding::Unavailable);
        }
    }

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
    fn x11_pairs_raw_capture_with_xtest_and_tracks_focus_over_ewmh() {
        let mut x11 = capabilities(false, false, false);
        x11.compositor = Compositor::X11;
        x11.has_dev_input = true;
        x11.has_x11_output = true;
        x11.has_window_tracker = true;
        assert_eq!(default_evdev_output(&x11), InjectorBackend::Xtest);
        assert_eq!(
            WindowTrackerKind::for_compositor(Compositor::X11),
            Some(WindowTrackerKind::X11)
        );
        let plan = plan_routes(&x11, true, allow_all);
        let standing = |id: &str| {
            plan.routes
                .iter()
                .find(|route| route.contract.id == id)
                .expect("route in catalog")
                .standing
        };
        assert_eq!(standing("x11-evdev-xtest"), RouteStanding::RequiresConsent);
        assert_eq!(standing("ibus"), RouteStanding::Recommended);
        for id in ["input-method-v2", "sway-evdev-wlroots", "kde-evdev-libei"] {
            assert_eq!(standing(id), RouteStanding::Unavailable, "{id}");
        }
        // Never offered in a Wayland session.
        let mut kde = capabilities(true, true, false);
        kde.compositor = Compositor::KdePlasma;
        kde.has_dev_input = true;
        let plan = plan_routes(&kde, false, allow_all);
        let route = plan
            .routes
            .iter()
            .find(|route| route.contract.id == "x11-evdev-xtest")
            .unwrap();
        assert_eq!(route.standing, RouteStanding::Unavailable);
        assert_eq!(parse_backend("xtest"), Ok(InjectorBackend::Xtest));
        assert_eq!(route_id_for("evdev", "xtest"), "x11-evdev-xtest");

        let mut unprobed_x11 = x11.clone();
        unprobed_x11.has_x11_output = false;
        let blocked = plan_routes(&unprobed_x11, true, allow_all);
        assert_eq!(
            blocked
                .routes
                .iter()
                .find(|route| route.contract.id == "x11-evdev-xtest")
                .unwrap()
                .standing,
            RouteStanding::Unavailable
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
    fn the_explanation_names_the_tracker_each_desktop_uses() {
        for (compositor, available, expected) in [
            (Compositor::KdePlasma, true, "KWin scripting bridge"),
            (Compositor::Gnome, true, "GNOME Shell extension"),
            (Compositor::Niri, true, "niri IPC"),
            (Compositor::Wayfire, true, "wlr foreign toplevel"),
            (Compositor::Sway, false, "none"),
        ] {
            let capabilities = Capabilities {
                compositor,
                has_window_tracker: available,
                ..Capabilities::default()
            };
            let explanation = select_backend(&capabilities, None, None)
                .unwrap()
                .explanation();
            assert!(
                explanation.contains(&format!("  window tracking: {expected}\n")),
                "{compositor:?}: {explanation}"
            );
        }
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
        assert!(!Compositor::Niri.has_keyboard_layout_provider());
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

        assert!(labwc_pid_value_is_valid(OsStr::new("123"), |pid| {
            assert_eq!(pid, 123);
            Some("labwc\n".into())
        }));
        assert!(!labwc_pid_value_is_valid(OsStr::new("not-a-pid"), |_| {
            Some("labwc".into())
        }));
        assert!(!labwc_pid_value_is_valid(OsStr::new("123"), |_| {
            Some("hyprland\n".into())
        }));
        assert!(!labwc_pid_value_is_valid(OsStr::new("123"), |_| None));
    }

    #[test]
    fn mir_offers_no_route_that_needs_key_pass_through() {
        assert!(!input_method_uses_virtual_keyboard_pass_through(
            Compositor::Mir,
            false
        ));
        let mut mir = capabilities(true, true, false);
        mir.compositor = Compositor::Mir;
        let plan = plan_routes(&mir, false, allow_all);
        for id in ["input-method-v2", "sway-evdev-wlroots", "kde-evdev-libei"] {
            let route = plan
                .routes
                .iter()
                .find(|route| route.contract.id == id)
                .expect("route in catalog");
            assert_eq!(route.standing, RouteStanding::Unavailable, "{id}");
        }
        assert_eq!(WindowTrackerKind::for_compositor(Compositor::Mir), None);
    }

    #[test]
    fn desktops_without_a_layout_source_offer_no_raw_input_route() {
        for compositor in [
            Compositor::Cosmic,
            Compositor::Niri,
            Compositor::Labwc,
            Compositor::Wayfire,
        ] {
            let mut session = capabilities(true, true, false);
            session.compositor = compositor;
            let plan = plan_routes(&session, false, allow_all);
            assert_eq!(
                plan.recommended().map(RecommendedRoute::id),
                Some("input-method-v2")
            );
            for route in &plan.routes {
                if route.contract.requires_raw_input() {
                    assert_eq!(
                        route.standing,
                        RouteStanding::Unavailable,
                        "{} has no keyboard layout source on {compositor:?}",
                        route.contract.id
                    );
                }
            }
            assert_eq!(default_evdev_output(&session), InjectorBackend::Wlroots);
        }
    }

    #[test]
    fn recommended_route_never_selects_raw_input() {
        // Every raw-input route available, nothing else.
        let capabilities = capabilities(false, true, true);
        let plan = plan_routes(&capabilities, false, allow_all);
        assert_eq!(plan.recommended(), None);
        for route in &plan.routes {
            if route.contract.requires_raw_input() {
                assert_ne!(route.standing, RouteStanding::Recommended);
                assert_ne!(route.standing, RouteStanding::Available);
            }
        }
        assert!(plan
            .routes
            .iter()
            .any(|route| route.standing == RouteStanding::RequiresConsent));
    }

    #[test]
    fn desktop_name_is_only_a_portal_candidate_not_a_ready_eis_path() {
        let caps = capabilities(false, true, false);
        let plan = plan_routes(&caps, false, allow_all);
        let route = plan
            .routes
            .iter()
            .find(|route| route.contract.id == "kde-evdev-libei")
            .unwrap();
        assert_eq!(route.standing, RouteStanding::RequiresConsent);
        assert_eq!(route.assessment.supported, AssessmentEvidence::Unknown);
        assert_eq!(
            route.assessment.authorized,
            AssessmentEvidence::RequiresAction
        );
        assert_eq!(route.assessment.connected, AssessmentEvidence::Unknown);
        let portal = route.assessment.portal.as_ref().unwrap();
        assert!(portal.provider_candidate);
        assert_eq!(
            portal.implementation_discovered,
            AssessmentEvidence::Unknown
        );
        assert_eq!(portal.interface_available, AssessmentEvidence::Unknown);
        assert_eq!(portal.authorization, PortalAuthorization::NotRequested);
        assert!(!portal.direct_eis_socket_configured);
        assert_eq!(portal.eis_connected, AssessmentEvidence::Unknown);
        assert_eq!(portal.injection_negotiated, AssessmentEvidence::Unknown);
        assert_eq!(portal.injection_verified, AssessmentEvidence::Unknown);
        assert!(route
            .reason
            .contains("portal authorization has not been requested"));

        let input_method_capabilities = capabilities(true, false, false);
        let input_method_plan = plan_routes(&input_method_capabilities, false, allow_all);
        let input_method = input_method_plan
            .routes
            .iter()
            .find(|route| route.contract.id == "input-method-v2")
            .unwrap();
        assert_eq!(
            input_method.standing,
            RouteStanding::RecommendedAfterAuthorization
        );
        assert_eq!(
            input_method_plan.recommended().map(RecommendedRoute::id),
            Some("input-method-v2")
        );
        assert!(input_method
            .reason
            .contains("desktop authorization is required"));
        assert_eq!(
            input_method.assessment.supported,
            AssessmentEvidence::Unknown
        );
        assert!(input_method.assessment.portal.is_some());
    }

    #[test]
    fn certification_evidence_outranks_route_kind() {
        let ibus = catalog_for_tests().iter().find(|r| r.id == "ibus").unwrap();
        let input_method = catalog_for_tests()
            .iter()
            .find(|r| r.id == "input-method-v2")
            .unwrap();
        // Both experimental today: native input-method ranks first.
        assert!(route_rank(input_method) < route_rank(ibus));
        // A certified IBus would outrank an experimental input-method.
        let certified_ibus = (false, false, 1u8);
        assert!(certified_ibus < route_rank(input_method));
    }

    #[test]
    fn an_installable_ibus_engine_stays_selectable_without_claiming_registration() {
        // A fresh GNOME install: no input-method-v2, no raw input, IBus and
        // the engine installed but the component not yet where IBus reads it.
        // Setup provides the rest, so the GUI and CLI must both offer IBus.
        let capabilities = capabilities(false, false, false);
        for readiness in [IbusReadiness::Installable, IbusReadiness::NeedsRegistration] {
            let plan = plan_routes(&capabilities, readiness, allow_all);
            assert_eq!(
                plan.recommended().map(|route| route.contract().id.as_str()),
                Some("ibus"),
                "{readiness:?}"
            );
            let ibus = plan
                .routes
                .iter()
                .find(|route| route.contract.id == "ibus")
                .unwrap();
            assert_eq!(ibus.assessment.installed, AssessmentEvidence::Yes);
            assert_eq!(
                ibus.assessment.supported,
                AssessmentEvidence::RequiresAction
            );
            assert!(ibus.assessment.requires_user_action);
        }
        let registered = plan_routes(&capabilities, IbusReadiness::Registered, allow_all);
        let ibus = registered
            .routes
            .iter()
            .find(|route| route.contract.id == "ibus")
            .unwrap();
        assert_eq!(ibus.assessment.supported, AssessmentEvidence::Yes);
        let missing = plan_routes(&capabilities, IbusReadiness::Unavailable, allow_all);
        assert_eq!(missing.recommended(), None);
        let ibus = missing
            .routes
            .iter()
            .find(|route| route.contract.id == "ibus")
            .unwrap();
        assert_eq!(ibus.standing, RouteStanding::Unavailable);
    }

    #[test]
    fn route_policy_covers_output_and_mandatory_pass_through() {
        let policy = |allowed: &[&str]| wayexpand_core::OrganizationPolicy {
            safe_mode: true,
            allowed_backends: allowed.iter().map(|name| (*name).to_owned()).collect(),
            ..wayexpand_core::OrganizationPolicy::default()
        };
        let route = |id: &str| route_contract_by_id(id).unwrap();
        let sway_capabilities = Capabilities {
            has_dev_input: true,
            has_virtual_keyboard: true,
            compositor: Compositor::Sway,
            ..Capabilities::default()
        };
        // Sway: evdev pairs with the wlroots virtual keyboard, and so does
        // input-method-v2's key pass-through.
        let sway = |policy: &wayexpand_core::OrganizationPolicy, id: &str| {
            route_allowed_by_policy_in(policy, route(id), Compositor::Sway, false)
        };
        // wlroots allowed, libei denied: evdev + wlroots is valid.
        assert!(sway(&policy(&["wlroots"]), "sway-evdev-wlroots"));
        assert!(setup_backend_allowed_in(
            &policy(&["wlroots"]),
            "evdev",
            &sway_capabilities
        ));
        // libei allowed, wlroots denied: the wlroots route is not offered.
        assert!(!sway(&policy(&["libei"]), "sway-evdev-wlroots"));
        assert!(!setup_backend_allowed_in(
            &policy(&["libei"]),
            "evdev",
            &sway_capabilities
        ));
        // input-method-v2 allowed, wlroots denied: its pass-through is.
        assert!(!sway(&policy(&["input-method-v2"]), "input-method-v2"));
        assert!(sway(
            &policy(&["input-method-v2", "wlroots"]),
            "input-method-v2"
        ));
        // input-method-v2 allowed, libei denied, where pass-through is libei.
        let kde = |policy: &wayexpand_core::OrganizationPolicy| {
            route_allowed_by_policy_in(
                policy,
                route("input-method-v2"),
                Compositor::KdePlasma,
                true,
            )
        };
        assert!(!kde(&policy(&["input-method-v2"])));
        assert!(kde(&policy(&["input-method-v2", "libei"])));
        // The planner reports such a route blocked, never recommended.
        let plan = plan_routes(
            &Capabilities {
                compositor: Compositor::Sway,
                has_input_method_v2: true,
                has_virtual_keyboard: true,
                ..Capabilities::default()
            },
            false,
            |contract| {
                route_allowed_by_policy_in(
                    &policy(&["input-method-v2"]),
                    contract,
                    Compositor::Sway,
                    false,
                )
            },
        );
        assert_eq!(plan.recommended(), None);
        // X11: raw capture types through XTEST.
        assert!(setup_backend_allowed_in(
            &policy(&["xtest"]),
            "evdev",
            &Capabilities {
                has_dev_input: true,
                compositor: Compositor::X11,
                ..Capabilities::default()
            }
        ));
        assert!(!setup_backend_allowed_in(
            &policy(&["libei"]),
            "evdev",
            &Capabilities {
                has_dev_input: true,
                compositor: Compositor::X11,
                ..Capabilities::default()
            }
        ));
        // Audit mode reports but does not block.
        let audit = wayexpand_core::OrganizationPolicy {
            safe_mode: false,
            ..policy(&["input-method-v2"])
        };
        assert!(sway(&audit, "input-method-v2"));
        assert_eq!(
            resolve_route(route("input-method-v2"), Compositor::Sway, false)
                .policy_backends()
                .collect::<Vec<_>>(),
            ["input-method-v2", "input-method-v2", "wlroots"]
        );
    }

    #[test]
    fn policy_blocked_routes_are_reported_not_recommended() {
        let capabilities = capabilities(true, false, true);
        let plan = plan_routes(&capabilities, true, |_| false);
        assert_eq!(plan.recommended(), None);
        assert!(plan
            .routes
            .iter()
            .filter(|route| route.contract.id == "ibus" || route.contract.id == "input-method-v2")
            .all(|route| route.standing == RouteStanding::BlockedByPolicy));
    }

    #[test]
    fn managed_capture_requirements_filter_setup_routes_independently() {
        let policy = wayexpand_core::OrganizationPolicy {
            safe_mode: true,
            require_exclusive_capture: true,
            ..wayexpand_core::OrganizationPolicy::default()
        };
        assert!(setup_allowed(&policy, "input-method"));
        assert!(setup_allowed(&policy, "ibus"));
        assert!(!setup_allowed(&policy, "evdev"));

        let evdev = catalog_for_tests()
            .iter()
            .find(|route| route.id == "kde-evdev-libei")
            .unwrap();
        assert!(!route_allowed_by_policy(&policy, evdev));

        // Audit mode reports but does not enforce the requirement.
        let audit = wayexpand_core::OrganizationPolicy {
            safe_mode: false,
            allowed_backends: vec!["input-method-v2".into()],
            ..policy
        };
        assert!(setup_allowed(&audit, "evdev"));
    }

    #[test]
    fn composition_aware_policy_blocks_all_current_setup_routes() {
        let policy = wayexpand_core::OrganizationPolicy {
            safe_mode: true,
            require_composition_aware: true,
            ..wayexpand_core::OrganizationPolicy::default()
        };
        for backend in ["input-method", "ibus", "evdev"] {
            assert!(
                !setup_allowed(&policy, backend),
                "{backend} does not currently report active external IME/preedit state"
            );
        }

        let audit = wayexpand_core::OrganizationPolicy {
            safe_mode: false,
            ..policy
        };
        for backend in ["input-method", "ibus", "evdev"] {
            assert!(setup_allowed(&audit, backend));
        }
    }

    #[test]
    fn atomic_capture_policy_also_filters_best_effort_setup_routes() {
        let policy = wayexpand_core::OrganizationPolicy {
            safe_mode: true,
            require_atomic_replace: true,
            ..wayexpand_core::OrganizationPolicy::default()
        };
        assert!(!setup_allowed(&policy, "evdev"));
        assert!(!setup_allowed(&policy, "ibus"));
        assert!(setup_allowed(&policy, "input-method"));
    }

    #[test]
    fn recommended_routes_have_complete_operator_contracts() {
        let route = recommended_route(&capabilities(false, false, false), true, allow_all)
            .expect("IBus is recommended when it is the only route");
        let contract = route.contract();
        assert!(!contract.id.is_empty());
        assert!(!contract.capture.is_empty());
        assert!(!contract.injection.is_empty());
        assert!(!contract.setup_backend.is_empty());
        assert!(!contract.setup_detail.is_empty());
        assert_eq!(route.setup_backend(), contract.setup_backend);
        let description = recommended_mode_description();
        assert!(description.contains("IBus"));
        assert!(description.contains("evdev"));
        assert!(description.contains("never automatically"));
    }

    #[test]
    fn route_catalog_separates_trigger_checks_from_delivery_and_application_result() {
        for route in catalog_for_tests() {
            assert_eq!(route.application_result, "unobservable", "{}", route.id);
            assert_eq!(
                route.atomic_replace,
                route.output_transaction == "atomic_protocol_batch",
                "{} atomic flag disagrees with its output transaction",
                route.id
            );
        }

        let ibus = catalog_for_tests()
            .iter()
            .find(|route| route.id == "ibus")
            .unwrap();
        assert_eq!(
            ibus.trigger_precondition,
            "surrounding_text_matches_trigger"
        );
        assert_eq!(ibus.output_transaction, "separate_delete_and_commit");
        assert!(!ibus.atomic_replace);

        let input_method = catalog_for_tests()
            .iter()
            .find(|route| route.id == "input-method-v2")
            .unwrap();
        assert_eq!(
            input_method.trigger_precondition,
            "surrounding_text_matches_trigger"
        );
        assert_eq!(input_method.output_transaction, "atomic_protocol_batch");
        assert_eq!(input_method.application_result, "unobservable");
    }

    #[test]
    fn daemon_route_status_resolves_through_the_shared_contract() {
        let contract = route_contract_for("input-method", "input-method-v2").unwrap();
        assert_eq!(contract.id, "input-method-v2");
        assert_eq!(route_id_for("input-method", "none"), "input-method-v2");
        assert_eq!(
            route_contract_by_id("input-method-v2").unwrap().id,
            "input-method-v2"
        );
        assert_eq!(route_id_for("stdin", "libei"), "stdin-test");
        assert_eq!(route_id_for("unknown", "backend"), "unknown");
        assert!(route_contract_for("unknown", "backend").is_none());
        assert!(route_contract_by_id("unknown").is_none());
    }

    #[test]
    fn route_maturity_is_a_known_value_and_none_is_certified_yet() {
        for route in catalog_for_tests() {
            assert!(
                matches!(route.status.as_str(), "experimental" | "supported"),
                "{} has unknown status {:?}",
                route.id,
                route.status
            );
            // Flip this only together with published evidence in
            // docs/SUPPORT_MATRIX.md (promotion policy).
            assert!(!route.is_certified(), "{} claims certification", route.id);
        }
    }

    #[test]
    fn every_resolved_pair_status_resolves_to_a_route_contract() {
        // The exact (source, backend) values the resolver hands the daemon,
        // plus their canonical status labels, must all find a contract.
        let input_method = ResolvedBackendPair::InputMethod;
        assert_eq!(
            route_contract_for(input_method.source(), input_method.backend())
                .unwrap()
                .id,
            "input-method-v2"
        );
        assert_eq!(
            route_contract_for("input-method", "none").unwrap().id,
            "input-method-v2"
        );
        assert_eq!(
            route_contract_for("input-method", "libei").unwrap().id,
            "input-method-v2"
        );
        for (pair, id) in [
            (
                ResolvedBackendPair::Evdev(InjectorBackend::Libei),
                "kde-evdev-libei",
            ),
            (
                ResolvedBackendPair::Evdev(InjectorBackend::Wlroots),
                "sway-evdev-wlroots",
            ),
        ] {
            assert_eq!(
                route_contract_for(pair.source(), pair.backend())
                    .unwrap()
                    .id,
                id
            );
            assert_eq!(
                route_contract_for(pair.source(), injection_status_label(pair.backend()))
                    .unwrap()
                    .id,
                id
            );
            assert_eq!(route_id_for(pair.source(), pair.backend()), id);
            assert_eq!(route_contract_by_id(id).unwrap().id, id);
        }
        assert_eq!(
            route_contract_for("evdev", "wlroots-virtual-keyboard")
                .unwrap()
                .id,
            "sway-evdev-wlroots"
        );
        assert!(route_contract_for("evdev", "none").is_none());
        assert!(route_contract_for("stdin", "none").is_none());
    }
}
