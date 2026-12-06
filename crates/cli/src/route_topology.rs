//! The WayExpand route a person selected with setup, as one model shared
//! by the login refresh, its readiness check and diagnostics.
//!
//! Setup leaves at most one of these enabled. `wayexpand.service` is the
//! stdin test harness, never an onboarding route, so it is not part of
//! any topology.

use anyhow::Result;

use crate::services::UserService;
use crate::setup_service::{ReadinessPoll, RouteReadiness};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Topology {
    /// Input Method v2 capture and output in one service.
    InputMethod,
    /// Raw evdev capture everywhere.
    GlobalEvdev,
    /// Raw evdev capture limited to an application list (terminals or
    /// browsers), usually beside IBus.
    ScopedEvdev,
    /// IBus captures; the control service supplies quick insertion and
    /// libei output beside it.
    IbusWithControl,
}

impl Topology {
    /// The service the login refresh restarts or recovers.
    pub(crate) fn unit(self) -> &'static str {
        match self {
            Self::InputMethod => "wayexpand-input-method.service",
            Self::GlobalEvdev | Self::ScopedEvdev => "wayexpand-evdev.service",
            Self::IbusWithControl => "wayexpand-control.service",
        }
    }

    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::InputMethod => "the Input Method route",
            Self::GlobalEvdev => "the evdev route",
            Self::ScopedEvdev => "the application-scoped evdev route",
            Self::IbusWithControl => "the IBus route's control service",
        }
    }
}

/// The units whose enablement selects a topology.
pub(crate) const TOPOLOGY_UNITS: [&str; 3] = [
    "wayexpand-input-method.service",
    "wayexpand-evdev.service",
    "wayexpand-control.service",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selection {
    None,
    One(Topology),
    /// More than one is enabled: never guess which one was meant.
    Ambiguous,
}

/// Choose from the enabled units and whether the evdev scope drop-in exists.
pub(crate) fn select(enabled_units: &[&str], evdev_scoped: bool) -> Selection {
    let enabled = TOPOLOGY_UNITS
        .iter()
        .copied()
        .filter(|unit| enabled_units.contains(unit))
        .collect::<Vec<_>>();
    match enabled.as_slice() {
        [] => Selection::None,
        ["wayexpand-input-method.service"] => Selection::One(Topology::InputMethod),
        ["wayexpand-evdev.service"] if evdev_scoped => Selection::One(Topology::ScopedEvdev),
        ["wayexpand-evdev.service"] => Selection::One(Topology::GlobalEvdev),
        ["wayexpand-control.service"] => Selection::One(Topology::IbusWithControl),
        _ => Selection::Ambiguous,
    }
}

pub(crate) fn evdev_scoped() -> bool {
    crate::setup_ibus::terminal_drop_in().is_some_and(|path| path.exists())
}

/// How a topology's daemon is judged ready: the same checks setup applies
/// when it starts that route, never a separate predicate.
pub(crate) enum ReadinessCheck {
    Route(crate::setup_service::ExpectedSetupRoute),
    Companion(UserService),
}

impl ReadinessCheck {
    pub(crate) fn for_topology(topology: Topology) -> Result<Self> {
        Ok(match topology {
            Topology::InputMethod => {
                Self::Route(crate::setup::expected_setup_route("input-method")?)
            }
            Topology::GlobalEvdev => Self::Route(crate::setup::expected_setup_route("evdev")?),
            Topology::ScopedEvdev => Self::Companion(UserService::Evdev),
            Topology::IbusWithControl => Self::Companion(UserService::Control),
        })
    }

    pub(crate) fn poll(&self, response: &str) -> ReadinessPoll<()> {
        let status = wayexpand_core::DaemonStatus::parse(response);
        let authorization_required = crate::setup_service::status_awaits_authorization(&status);
        match self {
            Self::Route(expected) => {
                match crate::setup_service::assess_route_status(&status, expected) {
                    RouteReadiness::Ready { .. }
                    | RouteReadiness::AwaitingCompatibleApplication { .. } => {
                        ReadinessPoll::Ready(())
                    }
                    RouteReadiness::ConnectedButBlocked { reason, .. } => {
                        ReadinessPoll::GaveUp(reason)
                    }
                    RouteReadiness::Waiting {
                        reason,
                        authorization_required,
                    } => ReadinessPoll::Waiting {
                        reason,
                        authorization_required,
                    },
                }
            }
            Self::Companion(service) => {
                let problem = crate::doctor::status::status_as_json(response)
                    .map_err(|error| error.to_string())
                    .and_then(|json| {
                        crate::setup_ibus::companion_readiness_error(*service, &json)
                            .map_or(Ok(()), Err)
                    });
                match problem {
                    Ok(()) => ReadinessPoll::Ready(()),
                    Err(reason) => ReadinessPoll::Waiting {
                        reason,
                        authorization_required,
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_harness_is_never_an_onboarding_route() {
        assert_eq!(select(&["wayexpand.service"], false), Selection::None);
        assert_eq!(
            select(&["wayexpand.service", "wayexpand-control.service"], false),
            Selection::One(Topology::IbusWithControl)
        );
    }

    #[test]
    fn each_setup_route_selects_its_topology() {
        assert_eq!(
            select(&["wayexpand-input-method.service"], false),
            Selection::One(Topology::InputMethod)
        );
        assert_eq!(
            select(&["wayexpand-evdev.service"], false),
            Selection::One(Topology::GlobalEvdev)
        );
        assert_eq!(
            select(&["wayexpand-evdev.service"], true),
            Selection::One(Topology::ScopedEvdev)
        );
        // GNOME/KDE IBus setup enables only the control companion.
        let ibus = select(&["wayexpand-control.service"], false);
        assert_eq!(ibus, Selection::One(Topology::IbusWithControl));
        assert_eq!(
            Topology::IbusWithControl.unit(),
            "wayexpand-control.service"
        );
        assert_eq!(
            select(
                &["wayexpand-control.service", "wayexpand-evdev.service"],
                true
            ),
            Selection::Ambiguous
        );
        assert_eq!(select(&[], true), Selection::None);
    }

    #[test]
    fn a_companion_is_ready_only_by_the_companion_checks() {
        let check = ReadinessCheck::Companion(UserService::Control);
        // A different route's daemon (input method) does not satisfy the
        // IBus control companion's checks.
        let other = format!(
            "running\nstatus_schema={}\nsource=input-method\nbackend=input-method-v2\nstate=connected\nroute_available=true\n",
            wayexpand_core::CONTROL_STATUS_SCHEMA
        );
        assert!(matches!(check.poll(&other), ReadinessPoll::Waiting { .. }));
    }
}
