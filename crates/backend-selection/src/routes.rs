//! Route contracts, availability planning, and organization-policy filtering.

use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

use super::{Capabilities, Compositor};
pub use wayexpand_backend_ibus::IbusReadiness;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteBackend {
    IBus,
    Evdev,
    Libei,
    WlrootsVirtualKeyboard,
    InputMethodV2,
    Xtest,
    Uinput,
}

impl RouteBackend {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "ibus" => Self::IBus,
            "evdev" => Self::Evdev,
            "libei" => Self::Libei,
            "wlroots-virtual-keyboard" => Self::WlrootsVirtualKeyboard,
            "input-method-v2" => Self::InputMethodV2,
            "xtest" => Self::Xtest,
            "uinput" => Self::Uinput,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RecommendedRoute(&'static RouteContract);

impl PartialEq for RecommendedRoute {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Eq for RecommendedRoute {}

#[derive(Debug, Deserialize)]
pub struct RouteContract {
    pub id: String,
    pub label: String,
    pub capture: String,
    pub injection: String,
    pub sensitive_fields: bool,
    pub sensitive_field_support: SensitiveFieldSupport,
    /// What the route checks before attempting to erase the trigger. This is
    /// independent of whether output is atomic or the application result can
    /// be observed.
    pub trigger_precondition: String,
    /// How deletion and insertion are submitted to the client/compositor.
    pub output_transaction: String,
    /// Whether this route can observe that the application applied the text.
    /// User-confirmed desktop tests are separate from route-level evidence.
    pub application_result: String,
    pub atomic_replace: bool,
    /// Whether this route has a stable target identity while replacement is
    /// in flight. This does not imply that the identity is certified on a
    /// particular compositor.
    pub destination_identity_available: bool,
    /// Whether target identity has been demonstrated on a real compositor.
    pub destination_identity_verified: bool,
    /// Whether new physical input can interrupt an output transaction.
    pub physical_input_interruption_observable: bool,
    /// Whether interruption observation has been demonstrated on a real
    /// compositor session.
    pub physical_input_interruption_verified: bool,
    /// Whether the route can determine the outcome applied to the target,
    /// rather than only observing backend/protocol acknowledgement.
    pub recovery_outcome_known: bool,
    pub app_identity: String,
    pub focus_tracking: bool,
    /// Route maturity from the reviewed catalog. The production certification
    /// gate promotes a route to `supported`; `experimental` remains the
    /// default until that evidence is accepted.
    pub status: String,
    pub setup_backend: String,
    pub setup_detail: String,
}

/// Checked-in operator guidance for one desktop environment. Technical
/// readiness still comes from the live assessment; this profile only links
/// that evidence to reviewed setup guidance and known limitations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopIntegrationProfile {
    pub id: String,
    pub desktop: String,
    pub recommended_route_id: String,
    pub supported_injection_backends: Vec<String>,
    pub required_permissions: Vec<String>,
    pub setup_instructions: Vec<String>,
    pub known_limitations: Vec<String>,
    pub verified_applications: Vec<String>,
    pub last_certification_result: String,
}

#[derive(Debug, Deserialize)]
pub struct SensitiveFieldSupport {
    pub implemented: bool,
    pub protocol_signal: String,
    pub compositor_observation: String,
    pub certified: bool,
}

impl RouteContract {
    /// The strongest trigger-replacement guarantee this route declares.
    /// Application-level application of the result is reported separately.
    pub fn replacement_guarantee(&self) -> &'static str {
        if self.atomic_replace {
            "atomic"
        } else if self.trigger_precondition == "surrounding_text_matches_trigger" {
            "verified"
        } else if self.trigger_precondition == "focus_checked_with_compatibility_consent" {
            "best-effort"
        } else {
            "unsupported"
        }
    }

    /// The production certification validator promotes reviewed routes to
    /// `supported`. Use that same catalog value when ranking routes and
    /// describing certification readiness.
    pub fn is_certified(&self) -> bool {
        self.status == "supported"
    }

    /// Requirements this route has not yet demonstrated for production
    /// replacement. Keep each guarantee independent so operators can see
    /// whether the gap is destination binding, transaction behavior,
    /// interruption handling, sensitive-field protection, or recovery.
    pub fn production_integrity_gaps(&self) -> Vec<&'static str> {
        let mut gaps = Vec::new();
        if !self.destination_identity_available {
            gaps.push("destination identity unavailable");
        }
        if !self.destination_identity_verified {
            gaps.push("destination identity not verified on a real compositor");
        }
        if !self.atomic_replace {
            gaps.push("atomic replacement unavailable");
        }
        if !self.physical_input_interruption_observable {
            gaps.push("physical-input interruption not observable");
        }
        if !self.physical_input_interruption_verified {
            gaps.push("physical-input interruption not verified on a real compositor");
        }
        if !self.sensitive_field_support.implemented {
            gaps.push("sensitive-field state not observable");
        }
        if !self.sensitive_field_support.certified {
            gaps.push("sensitive-field handling not certified");
        }
        if self.application_result != "observable" {
            gaps.push("application result unobservable");
        }
        if !self.recovery_outcome_known {
            gaps.push("recovery outcome unknown");
        }
        if self.trigger_precondition != "surrounding_text_matches_trigger" {
            gaps.push("trigger not verified against target text");
        }
        if !self.is_certified() {
            gaps.push("route not production-supported");
        }
        gaps
    }

    pub fn capture_backend(&self) -> Option<RouteBackend> {
        RouteBackend::parse(&self.capture)
    }

    pub fn injection_backend(&self) -> Option<RouteBackend> {
        RouteBackend::parse(&self.injection)
    }

    pub fn requires_raw_input(&self) -> bool {
        self.capture == "evdev"
    }
}

#[derive(Debug, Deserialize)]
struct RouteCatalog {
    recommended_description: String,
    routes: Vec<RouteContract>,
    #[serde(default)]
    desktop_profiles: Vec<DesktopIntegrationProfile>,
}

static ROUTE_CATALOG: OnceLock<RouteCatalog> = OnceLock::new();

fn route_catalog() -> &'static RouteCatalog {
    ROUTE_CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../routes.json"))
            .expect("checked-in certification route contract must be valid")
    })
}

pub fn recommended_mode_description() -> &'static str {
    &route_catalog().recommended_description
}

pub fn desktop_integration_profiles() -> &'static [DesktopIntegrationProfile] {
    &route_catalog().desktop_profiles
}

pub fn desktop_integration_profile(id: &str) -> Option<&'static DesktopIntegrationProfile> {
    desktop_integration_profiles()
        .iter()
        .find(|profile| profile.id == id)
}

pub fn injection_status_label(backend: &str) -> &str {
    match backend {
        "wlroots" => "wlroots-virtual-keyboard",
        other => other,
    }
}

pub fn route_contract_for(source: &str, injection: &str) -> Option<&'static RouteContract> {
    let (capture, injection) = match source {
        "input-method" | "input-method-v2" => ("input-method-v2", "input-method-v2"),
        other => (other, injection_status_label(injection)),
    };
    route_catalog()
        .routes
        .iter()
        .find(|route| route.capture == capture && route.injection == injection)
}

/// Return the stable catalog ID for a capture/injection pair reported by a
/// running daemon. The stdin route is a test harness and is intentionally not
/// part of the selectable production route catalog.
pub fn route_id_for(source: &str, injection: &str) -> &'static str {
    if source == "stdin" {
        return "stdin-test";
    }
    route_contract_for(source, injection)
        .map(|route| route.id.as_str())
        .unwrap_or("unknown")
}

pub fn route_contract_by_id(id: &str) -> Option<&'static RouteContract> {
    route_catalog().routes.iter().find(|route| route.id == id)
}

impl RecommendedRoute {
    pub fn contract(self) -> &'static RouteContract {
        self.0
    }

    pub fn id(self) -> &'static str {
        &self.0.id
    }

    pub fn capture_label(self) -> &'static str {
        &self.contract().capture
    }

    pub fn injection_label(self) -> &'static str {
        &self.contract().injection
    }

    pub fn setup_backend(self) -> &'static str {
        &self.contract().setup_backend
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteStanding {
    Recommended,
    /// Best automatic route once the desktop permission prompt is approved.
    RecommendedAfterAuthorization,
    Available,
    /// Technically plausible, but needs a desktop authorization step.
    RequiresAuthorization,
    RequiresConsent,
    BlockedByPolicy,
    Unavailable,
}

impl RouteStanding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recommended => "recommended",
            Self::RecommendedAfterAuthorization => "recommended-after-authorization",
            Self::Available => "available",
            Self::RequiresAuthorization => "requires-authorization",
            Self::RequiresConsent => "requires-consent",
            Self::BlockedByPolicy => "blocked-by-policy",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlannedRoute {
    pub contract: &'static RouteContract,
    pub standing: RouteStanding,
    pub reason: &'static str,
    /// Normalized suitability and readiness facts used by CLI and GUI.
    pub assessment: BackendAssessment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssessmentEvidence {
    Yes,
    No,
    Unknown,
    RequiresAction,
}

impl AssessmentEvidence {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Unknown => "unknown",
            Self::RequiresAction => "requires_action",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendLimitation {
    GlobalKeyboardObservation,
    NoSensitiveFieldDetection,
    NonAtomicReplacement,
    LayoutMayBeUnknown,
    PortalConsentRequired,
    NoCertifiedTargetIntegrity,
}

impl BackendLimitation {
    pub fn description(self) -> &'static str {
        match self {
            Self::GlobalKeyboardObservation => "Requires access to keyboard event devices and observes input globally.",
            Self::NoSensitiveFieldDetection => "Cannot reliably identify password or other sensitive fields.",
            Self::NonAtomicReplacement => "Trigger deletion and replacement insertion are separate operations.",
            Self::LayoutMayBeUnknown => "The active keyboard layout may be unavailable; the route must refuse matching rather than guess.",
            Self::PortalConsentRequired => "A desktop portal may request authorization before an EIS connection is available.",
            Self::NoCertifiedTargetIntegrity => "This route has not passed real-session target-integrity certification.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PortalAuthorization {
    NotRequested,
    Granted,
    Denied,
    Unknown,
}

impl PortalAuthorization {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRequested => "not_requested",
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortalProgress {
    /// Desktop-name discovery is a candidate hint, not a provider probe.
    pub provider_candidate: bool,
    /// No non-interactive implementation probe is currently available.
    pub implementation_discovered: AssessmentEvidence,
    pub interface_available: AssessmentEvidence,
    pub authorization: PortalAuthorization,
    pub direct_eis_socket_configured: bool,
    pub eis_connected: AssessmentEvidence,
    pub injection_negotiated: AssessmentEvidence,
    pub injection_verified: AssessmentEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackendAssessment {
    pub backend_id: &'static str,
    pub installed: AssessmentEvidence,
    pub supported: AssessmentEvidence,
    pub authorized: AssessmentEvidence,
    pub connected: AssessmentEvidence,
    pub policy_allowed: bool,
    pub certified: bool,
    pub requires_user_action: bool,
    pub limitations: Vec<BackendLimitation>,
    pub portal: Option<PortalProgress>,
}

#[derive(Debug, Clone)]
pub struct RoutePlan {
    pub routes: Vec<PlannedRoute>,
}

impl RoutePlan {
    pub fn recommended(&self) -> Option<RecommendedRoute> {
        self.routes
            .iter()
            .find(|route| {
                matches!(
                    route.standing,
                    RouteStanding::Recommended | RouteStanding::RecommendedAfterAuthorization
                )
            })
            .map(|route| RecommendedRoute(route.contract))
    }
}

pub(super) fn route_rank(route: &RouteContract) -> (bool, bool, u8) {
    let kind = match route.capture.as_str() {
        "input-method-v2" => 0,
        "ibus" => 1,
        _ => 2,
    };
    (route.requires_raw_input(), !route.is_certified(), kind)
}

fn route_availability(
    route: &RouteContract,
    capabilities: &Capabilities,
    ibus: IbusReadiness,
) -> Result<(), &'static str> {
    route_availability_with_layout_fallback(
        route,
        capabilities,
        ibus,
        crate::configured_xkb_fallback_requested(),
    )
}

fn route_availability_with_layout_fallback(
    route: &RouteContract,
    capabilities: &Capabilities,
    ibus: IbusReadiness,
    configured_layout_fallback: bool,
) -> Result<(), &'static str> {
    let libei_reachable = capabilities.has_direct_libei_socket;
    let virtual_keyboard_pass_through = crate::input_method_uses_virtual_keyboard_pass_through(
        capabilities.compositor,
        capabilities.has_direct_libei_socket,
    );
    match route.id.as_str() {
        // Setup installs and registers the component, so an installable
        // engine keeps the route available; the assessment says what is left.
        "ibus" if ibus.setup_can_provide() => Ok(()),
        "ibus" => Err("the WayExpand IBus engine is not installed or IBus is unavailable"),
        "input-method-v2" if !capabilities.has_input_method_v2 => {
            Err("the compositor does not offer zwp_input_method_manager_v2")
        }
        "input-method-v2"
            if virtual_keyboard_pass_through && !capabilities.has_virtual_keyboard =>
        {
            Err("the compositor does not offer the virtual keyboard used for key pass-through")
        }
        "input-method-v2" if virtual_keyboard_pass_through => Ok(()),
        "input-method-v2"
            if !libei_reachable
                && !matches!(
                    capabilities.compositor,
                    Compositor::KdePlasma | Compositor::Gnome
                ) =>
        {
            Err("libei key pass-through is unavailable for the exclusive input-method grab")
        }
        "input-method-v2" => Ok(()),
        "evdev-uinput" if !capabilities.has_dev_input => Err("no readable /dev/input keyboard"),
        "evdev-uinput" if !capabilities.has_uinput => {
            Err("/dev/uinput is unavailable or not writable by this user")
        }
        "evdev-uinput" if !capabilities.uinput_seat_supported => Err(
            "uinput cannot verify that its virtual keyboard targets the selected seat; use seat0 or another output route",
        ),
        "evdev-uinput"
            if !capabilities.has_keyboard_layout_provider
                && !configured_layout_fallback =>
        {
            Err("this session has no known active keyboard-layout provider")
        }
        "evdev-uinput" if capabilities.compositor == Compositor::Mir => Err(
            "uinput is unavailable on Mir because its input-method grab can capture synthetic keys",
        ),
        "evdev-uinput" => Ok(()),
        _ if route.requires_raw_input() && capabilities.dev_input_detection_incomplete => Err(
            "keyboard or seat metadata is incomplete; no permission change is recommended until the input device can be identified",
        ),
        _ if route.requires_raw_input()
            && !capabilities.has_dev_input
            && !capabilities.dev_input_permission_required =>
        {
            Err("no readable /dev/input keyboard")
        }
        // Protocol discovery alone is not a keyboard-layout source. Refuse
        // raw capture on desktops without a live provider unless an operator
        // explicitly supplies the limited single-layout XKB fallback.
        _ if route.requires_raw_input()
            && !crate::raw_evdev_layout_available(
                capabilities.compositor,
                configured_layout_fallback,
            ) =>
        {
            Err("raw evdev capture has no live keyboard layout source; configure an explicit single-layout XKB fallback to use this route")
        }
        // XTEST exists only in an X11 session; there, no Wayland route does.
        "x11-evdev-xtest" if capabilities.compositor != Compositor::X11 => {
            Err("XTEST output is only used in an X11 session")
        }
        "x11-evdev-xtest" if !capabilities.has_x11_output => Err(
            "the X server, XTEST/XKEYBOARD extensions, or verified keyboard layout is unavailable",
        ),
        "x11-evdev-xtest" if !capabilities.has_window_tracker => {
            Err("the X11 window manager does not publish _NET_ACTIVE_WINDOW")
        }
        "x11-evdev-xtest" => Ok(()),
        "kde-evdev-libei" | "sway-evdev-wlroots" if capabilities.compositor == Compositor::X11 => {
            Err("a Wayland route; this is an X11 session")
        }
        "kde-evdev-libei"
            if !libei_reachable
                && !matches!(
                    capabilities.compositor,
                    Compositor::KdePlasma | Compositor::Gnome
                ) =>
        {
            Err("no direct EIS socket; desktop candidate discovery is unavailable")
        }
        "sway-evdev-wlroots" if !capabilities.has_virtual_keyboard => {
            Err("the compositor does not offer the wlroots virtual-keyboard protocol")
        }
        "kde-evdev-libei" | "sway-evdev-wlroots" => Ok(()),
        _ => Err("this route is not known to the planner"),
    }
}

/// Rank every catalog route for this session. `ibus` is the IBus
/// integration's [`IbusReadiness`]; a plain `bool` means registered (`true`)
/// or unavailable (`false`).
pub fn plan_routes(
    capabilities: &Capabilities,
    ibus: impl Into<IbusReadiness>,
    allowed: impl Fn(&RouteContract) -> bool,
) -> RoutePlan {
    let ibus = ibus.into();
    let mut routes: Vec<PlannedRoute> = route_catalog()
        .routes
        .iter()
        .map(|contract| {
            let policy_allowed = allowed(contract);
            let (standing, reason) =
                match route_availability(contract, capabilities, ibus) {
                    Err(reason) => (RouteStanding::Unavailable, reason),
                    Ok(()) if !policy_allowed => (
                        RouteStanding::BlockedByPolicy,
                        "organization policy does not allow this route",
                    ),
                    Ok(()) if contract.requires_raw_input() => (
                        RouteStanding::RequiresConsent,
                        if !capabilities.has_dev_input
                            && capabilities.dev_input_permission_required
                        {
                            "raw keyboard device access may need administrator permission; setup will explain the explicit, opt-in step"
                        } else if uses_libei_passthrough(contract, capabilities)
                            && !capabilities.has_direct_libei_socket
                        {
                            "portal authorization has not been requested; desktop name is only a provider candidate"
                        } else {
                            "raw keyboard capture needs explicit consent; never selected automatically"
                        },
                    ),
                    Ok(())
                        if uses_libei_passthrough(contract, capabilities)
                            && !capabilities.has_direct_libei_socket
                            && matches!(capabilities.compositor, Compositor::KdePlasma | Compositor::Gnome) =>
                    {
                        (
                            RouteStanding::RequiresAuthorization,
                            "portal authorization has not been requested; desktop name is only a provider candidate",
                        )
                    }
                    Ok(()) => (RouteStanding::Available, "available"),
                };
            let assessment = assess_route(
                contract,
                capabilities,
                ibus,
                policy_allowed,
                standing,
            );
            PlannedRoute {
                contract,
                standing,
                reason,
                assessment,
            }
        })
        .collect();
    let standing_rank = |standing: RouteStanding| match standing {
        RouteStanding::Recommended | RouteStanding::Available => 0,
        RouteStanding::RecommendedAfterAuthorization | RouteStanding::RequiresAuthorization => 1,
        RouteStanding::RequiresConsent => 2,
        RouteStanding::BlockedByPolicy => 3,
        RouteStanding::Unavailable => 4,
    };
    routes.sort_by_key(|route| (standing_rank(route.standing), route_rank(route.contract)));
    if let Some(best) = routes
        .iter_mut()
        .find(|route| route.standing == RouteStanding::Available)
    {
        best.standing = RouteStanding::Recommended;
        best.reason = if best.contract.is_certified() {
            "highest-ranked certified route"
        } else {
            "highest-ranked available route; experimental until certified"
        };
    } else if let Some(best) = routes
        .iter_mut()
        .find(|route| route.standing == RouteStanding::RequiresAuthorization)
    {
        best.standing = RouteStanding::RecommendedAfterAuthorization;
        best.reason = "highest-ranked route; desktop authorization is required";
    }
    RoutePlan { routes }
}

fn assess_route(
    contract: &'static RouteContract,
    capabilities: &Capabilities,
    ibus: IbusReadiness,
    policy_allowed: bool,
    standing: RouteStanding,
) -> BackendAssessment {
    let portal_candidate = matches!(
        capabilities.compositor,
        Compositor::KdePlasma | Compositor::Gnome
    );
    let input_method = contract.id == "input-method-v2";
    let evdev = contract.requires_raw_input();
    let ibus_route = contract.id == "ibus";
    let installed = if ibus_route {
        if ibus.setup_can_provide() {
            AssessmentEvidence::Yes
        } else {
            AssessmentEvidence::No
        }
    } else {
        // The adapters are compiled into the WayExpand installation. Runtime
        // availability is represented independently in `supported`.
        AssessmentEvidence::Yes
    };
    let supported = if ibus_route {
        match ibus {
            IbusReadiness::Registered => AssessmentEvidence::Yes,
            IbusReadiness::Installable | IbusReadiness::NeedsRegistration => {
                AssessmentEvidence::RequiresAction
            }
            IbusReadiness::Unavailable => AssessmentEvidence::No,
        }
    } else if input_method {
        if !capabilities.has_input_method_v2 {
            AssessmentEvidence::No
        } else if crate::input_method_uses_virtual_keyboard_pass_through(
            capabilities.compositor,
            capabilities.has_direct_libei_socket,
        ) {
            if capabilities.has_virtual_keyboard {
                AssessmentEvidence::Yes
            } else {
                AssessmentEvidence::No
            }
        } else if capabilities.has_direct_libei_socket {
            AssessmentEvidence::Yes
        } else if portal_candidate {
            AssessmentEvidence::Unknown
        } else {
            AssessmentEvidence::No
        }
    } else if evdev && capabilities.dev_input_permission_required {
        AssessmentEvidence::RequiresAction
    } else if evdev && !capabilities.has_dev_input {
        AssessmentEvidence::No
    } else if contract.id == "evdev-uinput" {
        AssessmentEvidence::Yes
    } else if contract.injection == "wlroots-virtual-keyboard" {
        if capabilities.has_virtual_keyboard {
            AssessmentEvidence::Yes
        } else {
            AssessmentEvidence::No
        }
    } else if contract.injection == "libei" && capabilities.has_direct_libei_socket {
        AssessmentEvidence::Yes
    } else {
        AssessmentEvidence::Unknown
    };
    let uses_libei = uses_libei_passthrough(contract, capabilities);
    let portal = uses_libei.then_some(PortalProgress {
        provider_candidate: portal_candidate,
        implementation_discovered: AssessmentEvidence::Unknown,
        interface_available: AssessmentEvidence::Unknown,
        authorization: if portal_candidate && !capabilities.has_direct_libei_socket {
            PortalAuthorization::NotRequested
        } else {
            PortalAuthorization::Unknown
        },
        direct_eis_socket_configured: capabilities.has_direct_libei_socket,
        eis_connected: AssessmentEvidence::Unknown,
        injection_negotiated: AssessmentEvidence::Unknown,
        injection_verified: AssessmentEvidence::Unknown,
    });
    let mut limitations = Vec::new();
    if evdev {
        limitations.push(BackendLimitation::GlobalKeyboardObservation);
        if !contract.sensitive_fields {
            limitations.push(BackendLimitation::NoSensitiveFieldDetection);
        }
        limitations.push(BackendLimitation::LayoutMayBeUnknown);
    }
    if !contract.atomic_replace {
        limitations.push(BackendLimitation::NonAtomicReplacement);
    }
    if !contract.is_certified() {
        limitations.push(BackendLimitation::NoCertifiedTargetIntegrity);
    }
    if portal_candidate && uses_libei && !capabilities.has_direct_libei_socket {
        limitations.push(BackendLimitation::PortalConsentRequired);
    }
    BackendAssessment {
        backend_id: contract.id.as_str(),
        installed,
        supported,
        authorized: match portal.as_ref().map(|progress| progress.authorization) {
            Some(PortalAuthorization::Granted) => AssessmentEvidence::Yes,
            Some(PortalAuthorization::Denied) => AssessmentEvidence::No,
            Some(PortalAuthorization::NotRequested) => AssessmentEvidence::RequiresAction,
            Some(PortalAuthorization::Unknown) | None => AssessmentEvidence::Unknown,
        },
        // Static probes cannot establish that the daemon has connected.
        connected: AssessmentEvidence::Unknown,
        policy_allowed,
        certified: contract.is_certified(),
        requires_user_action: evdev
            || (ibus_route && !ibus.registered())
            || matches!(
                standing,
                RouteStanding::RequiresConsent | RouteStanding::RequiresAuthorization
            )
            || portal
                .as_ref()
                .is_some_and(|p| p.authorization == PortalAuthorization::NotRequested),
        limitations,
        portal,
    }
}

fn uses_libei_passthrough(contract: &RouteContract, capabilities: &Capabilities) -> bool {
    contract.injection == "libei"
        || (contract.id == "input-method-v2"
            && !crate::input_method_uses_virtual_keyboard_pass_through(
                capabilities.compositor,
                capabilities.has_direct_libei_socket,
            ))
}

/// The backends a route needs at runtime, by organization-policy name.
/// Input-method-v2 cannot run without key pass-through, so its pass-through
/// backend is as much a part of the route as its capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedRoute<'a> {
    pub capture: Option<&'static str>,
    pub injection: &'a str,
    pub pass_through: Option<&'static str>,
}

impl ResolvedRoute<'_> {
    /// Every policy backend name the route uses.
    pub fn policy_backends(&self) -> impl Iterator<Item = &str> + '_ {
        self.capture
            .into_iter()
            .chain(std::iter::once(self.injection))
            .chain(self.pass_through)
    }
}

/// The pass-through backend input-method-v2 uses in a session: the wlroots
/// virtual keyboard where the compositor offers clients no EIS server, libei
/// elsewhere. The daemon decides the same way.
pub fn input_method_pass_through_backend(
    compositor: Compositor,
    has_direct_libei_socket: bool,
) -> &'static str {
    if crate::input_method_uses_virtual_keyboard_pass_through(compositor, has_direct_libei_socket) {
        "wlroots"
    } else {
        "libei"
    }
}

fn injection_policy_name(injection: &str) -> &str {
    match injection {
        "ibus" => wayexpand_backend_ibus::IBUS_BACKEND_NAME,
        "input-method-v2" => "input-method-v2",
        "wlroots-virtual-keyboard" | "wlroots" => "wlroots",
        "uinput" => "uinput",
        "xtest" => "xtest",
        // Preserve unknown outputs so policy evaluates the actual backend
        // name. Treating one as libei would silently grant it whenever libei
        // is allowed and could also hide a newly added backend from admins.
        other => other,
    }
}

/// Resolve `route` for a session on `compositor`.
pub fn resolve_route<'a>(
    route: &'a RouteContract,
    compositor: Compositor,
    has_direct_libei_socket: bool,
) -> ResolvedRoute<'a> {
    match route.id.as_str() {
        "input-method-v2" => ResolvedRoute {
            capture: Some("input-method-v2"),
            injection: "input-method-v2",
            pass_through: Some(input_method_pass_through_backend(
                compositor,
                has_direct_libei_socket,
            )),
        },
        "ibus" => ResolvedRoute {
            capture: Some(wayexpand_backend_ibus::IBUS_BACKEND_NAME),
            injection: wayexpand_backend_ibus::IBUS_BACKEND_NAME,
            pass_through: None,
        },
        // Raw evdev capture has no policy name of its own; the daemon checks
        // the output it is paired with.
        _ => ResolvedRoute {
            capture: None,
            injection: injection_policy_name(&route.injection),
            pass_through: None,
        },
    }
}

/// Whether policy allows every backend `route` needs in a session on
/// `compositor`, and the route's capture and output capabilities. The
/// planner, setup, doctor and GUI all decide through this.
pub fn route_allowed_by_policy_in(
    policy: &wayexpand_core::OrganizationPolicy,
    route: &RouteContract,
    compositor: Compositor,
    has_direct_libei_socket: bool,
) -> bool {
    let enforcement = policy.effective_enforcement_policy();
    resolve_route(route, compositor, has_direct_libei_socket)
        .policy_backends()
        .all(|backend| enforcement.backend_allowed(backend))
        && setup_capabilities_allowed(policy, &route.setup_backend)
}

/// The native input route setup starts for `backend`.
fn setup_route_for(backend: &str) -> Option<&'static RouteContract> {
    let id = match backend {
        "ibus" => "ibus",
        "input-method" => "input-method-v2",
        _ => return None,
    };
    route_contract_by_id(id)
}

/// [`setup_backend_allowed`] for a resolved session capability snapshot.
pub fn setup_backend_allowed_in(
    policy: &wayexpand_core::OrganizationPolicy,
    backend: &str,
    capabilities: &crate::Capabilities,
) -> bool {
    setup_backend_allowed_for_session(policy, backend, capabilities, None)
}

/// Check the policy for the route the daemon will actually resolve from this
/// session's capabilities and optional explicit injector. This prevents raw
/// evdev policy from being inferred from input-method pass-through behavior.
pub fn setup_backend_allowed_for_session(
    policy: &wayexpand_core::OrganizationPolicy,
    backend: &str,
    capabilities: &crate::Capabilities,
    requested_output: Option<&str>,
) -> bool {
    if backend == "evdev" {
        let Ok(output) = crate::resolve_evdev_output(capabilities, requested_output) else {
            return false;
        };
        let Some(route) = route_contract_for("evdev", output.name()) else {
            return false;
        };
        return route_allowed_by_policy_in(
            policy,
            route,
            capabilities.compositor,
            capabilities.has_direct_libei_socket,
        );
    }
    setup_route_for(backend).is_some_and(|route| {
        route_allowed_by_policy_in(
            policy,
            route,
            capabilities.compositor,
            capabilities.has_direct_libei_socket,
        )
    })
}

/// Policy gate for explicitly requested raw capture with the output that
/// capability probing actually selected. This is separate from native
/// input-method pass-through, whose transport can differ from evdev output.
pub fn evdev_setup_allowed_with_output(
    policy: &wayexpand_core::OrganizationPolicy,
    output: &str,
) -> bool {
    let policy_backend = match output {
        "libei" => "libei",
        "wlroots" | "wlroots-virtual-keyboard" => "wlroots",
        "uinput" => "uinput",
        "xtest" => "xtest",
        _ => return false,
    };
    let enforcement = policy.effective_enforcement_policy();
    enforcement.backend_allowed(policy_backend) && setup_capabilities_allowed(policy, "evdev")
}

/// Whether policy allows the route `wayexpand setup --backend <backend>`
/// would start in this session, with every backend it needs.
pub fn setup_backend_allowed(policy: &wayexpand_core::OrganizationPolicy, backend: &str) -> bool {
    let capabilities = crate::probe_capabilities();
    setup_backend_allowed_for_session(
        policy,
        backend,
        &capabilities,
        std::env::var("WAYEXPAND_BACKEND").ok().as_deref(),
    )
}

/// The capture and output capability requirements of policy, for the
/// route setup starts as `backend`.
fn setup_capabilities_allowed(policy: &wayexpand_core::OrganizationPolicy, backend: &str) -> bool {
    use wayexpand_core::{InjectorCapabilities, InputSourceCapabilities, ReplacementGuarantee};
    let enforcement = policy.effective_enforcement_policy();
    match backend {
        "ibus" => enforcement
            .capability_violation_for_source(
                wayexpand_backend_ibus::injector_capabilities(),
                wayexpand_backend_ibus::source_capabilities(),
            )
            .is_none(),
        "input-method" => {
            let injector = InjectorCapabilities {
                atomic_replace: true,
                replacement_guarantee: ReplacementGuarantee::Atomic,
                full_unicode: true,
                ..InjectorCapabilities::default()
            };
            enforcement
                .capability_violation_for_source(injector, InputSourceCapabilities::INPUT_METHOD_V2)
                .is_none()
        }
        "evdev" | "evdev-uinput" => {
            let injector = InjectorCapabilities {
                replacement_guarantee: ReplacementGuarantee::BestEffort,
                ..InjectorCapabilities::default()
            };
            enforcement
                .capability_violation_for_source(injector, InputSourceCapabilities::EVDEV)
                .is_none()
        }
        _ => false,
    }
}

/// [`route_allowed_by_policy_in`] for this session, resolved from the same
/// environment the daemon reads.
pub fn route_allowed_by_policy(
    policy: &wayexpand_core::OrganizationPolicy,
    route: &RouteContract,
) -> bool {
    route_allowed_by_policy_in(
        policy,
        route,
        Compositor::detect(),
        wayexpand_core::direct_libei_socket_discovered(),
    )
}

pub fn recommended_route(
    capabilities: &Capabilities,
    ibus: impl Into<IbusReadiness>,
    allowed: impl Fn(&RouteContract) -> bool,
) -> Option<RecommendedRoute> {
    plan_routes(capabilities, ibus, allowed).recommended()
}

#[cfg(test)]
pub(super) fn catalog_for_tests() -> &'static [RouteContract] {
    &route_catalog().routes
}

#[cfg(test)]
mod resolved_route_tests {
    use super::{
        injection_policy_name, route_availability_with_layout_fallback,
        setup_backend_allowed_for_session,
    };
    use crate::{
        default_evdev_output, input_method_uses_virtual_keyboard_pass_through, plan_routes,
        raw_evdev_layout_available, route_contract_by_id, Capabilities, Compositor, IbusReadiness,
        InjectorBackend, RouteContract, RouteStanding,
    };

    #[test]
    fn unknown_injection_backend_keeps_its_policy_identity() {
        assert_eq!(injection_policy_name("libei"), "libei");
        assert_eq!(injection_policy_name("future-output"), "future-output");
    }

    #[test]
    fn uinput_uses_the_supplied_layout_fallback_for_every_desktop_without_a_provider() {
        let route = route_contract_by_id("evdev-uinput").unwrap();
        for compositor in [
            Compositor::Cosmic,
            Compositor::Niri,
            Compositor::Labwc,
            Compositor::Wayfire,
            Compositor::River,
            Compositor::Unknown,
        ] {
            let capabilities = Capabilities {
                has_dev_input: true,
                has_uinput: true,
                uinput_seat_supported: true,
                compositor,
                ..Capabilities::default()
            };
            assert!(
                route_availability_with_layout_fallback(
                    route,
                    &capabilities,
                    IbusReadiness::Unavailable,
                    false,
                )
                .is_err(),
                "{compositor:?}"
            );
            assert!(
                route_availability_with_layout_fallback(
                    route,
                    &capabilities,
                    IbusReadiness::Unavailable,
                    true,
                )
                .is_ok(),
                "{compositor:?}"
            );
        }
    }

    #[test]
    fn unsupported_desktop_raw_route_requires_explicit_static_layout() {
        let route: &'static RouteContract = route_contract_by_id("sway-evdev-wlroots").unwrap();
        let capabilities = Capabilities {
            has_virtual_keyboard: true,
            has_dev_input: true,
            compositor: Compositor::Cosmic,
            ..Capabilities::default()
        };
        assert!(route_availability_with_layout_fallback(
            route,
            &capabilities,
            IbusReadiness::Unavailable,
            false,
        )
        .is_err());
        assert!(route_availability_with_layout_fallback(
            route,
            &capabilities,
            IbusReadiness::Unavailable,
            true,
        )
        .is_ok());
    }

    #[test]
    fn route_plan_preserves_incomplete_keyboard_metadata_as_its_reason() {
        let capabilities = Capabilities {
            has_virtual_keyboard: true,
            dev_input_detection_incomplete: true,
            compositor: Compositor::Sway,
            ..Capabilities::default()
        };
        let plan = plan_routes(&capabilities, IbusReadiness::Unavailable, |_| true);
        let route = plan
            .routes
            .iter()
            .find(|route| route.contract.id == "sway-evdev-wlroots")
            .expect("catalog route exists");
        assert_eq!(route.standing, RouteStanding::Unavailable);
        assert!(route
            .reason
            .contains("keyboard or seat metadata is incomplete"));
        assert!(route.reason.contains("no permission change is recommended"));
    }

    #[test]
    fn raw_evdev_virtual_keyboard_output_is_independent_of_imv2_pass_through() {
        for compositor in [Compositor::River, Compositor::Unknown, Compositor::Mir] {
            let capabilities = Capabilities {
                has_virtual_keyboard: true,
                compositor,
                ..Capabilities::default()
            };
            assert_eq!(
                default_evdev_output(&capabilities),
                InjectorBackend::Wlroots
            );
        }
        let direct_eis = Capabilities {
            has_direct_libei_socket: true,
            has_virtual_keyboard: true,
            compositor: Compositor::Unknown,
            ..Capabilities::default()
        };
        assert_eq!(default_evdev_output(&direct_eis), InjectorBackend::Libei);
        assert!(!input_method_uses_virtual_keyboard_pass_through(
            Compositor::Mir,
            false
        ));
    }

    #[test]
    fn static_layout_fallback_covers_desktops_without_live_provider() {
        for compositor in [
            Compositor::Cosmic,
            Compositor::Niri,
            Compositor::Labwc,
            Compositor::Wayfire,
            Compositor::Mir,
            Compositor::Unknown,
        ] {
            assert!(!raw_evdev_layout_available(compositor, false));
            assert!(raw_evdev_layout_available(compositor, true));
        }
    }

    #[test]
    fn evdev_setup_policy_checks_the_resolved_output_not_imv2_passthrough() {
        let policy = wayexpand_core::OrganizationPolicy {
            safe_mode: true,
            allowed_backends: vec!["wlroots".into()],
            ..wayexpand_core::OrganizationPolicy::default()
        };
        let capabilities = Capabilities {
            has_dev_input: true,
            has_virtual_keyboard: true,
            compositor: Compositor::Sway,
            ..Capabilities::default()
        };

        assert!(setup_backend_allowed_for_session(
            &policy,
            "evdev",
            &capabilities,
            None,
        ));
        assert!(!setup_backend_allowed_for_session(
            &policy,
            "evdev",
            &capabilities,
            Some("libei"),
        ));
    }
}
