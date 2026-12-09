//! The WayExpand route a person selected with setup, as one model shared
//! by the login refresh, its readiness check and diagnostics.
//!
//! Setup leaves at most one of these enabled. `wayexpand.service` is the
//! stdin test harness, never an onboarding route, so it is not part of
//! any topology.

use anyhow::Result;
use std::{env, fs, path::PathBuf};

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
    /// IBus captures with no systemd companion service.
    IbusOnly,
    /// IBus captures; the control service supplies quick insertion and
    /// libei output beside it.
    IbusWithControl,
}

impl Topology {
    /// The service the login refresh restarts or recovers.
    pub(crate) fn unit(self) -> Option<&'static str> {
        match self {
            Self::InputMethod => Some("wayexpand-input-method.service"),
            Self::GlobalEvdev | Self::ScopedEvdev => Some("wayexpand-evdev.service"),
            Self::IbusOnly => None,
            Self::IbusWithControl => Some("wayexpand-control.service"),
        }
    }

    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::InputMethod => "the Input Method route",
            Self::GlobalEvdev => "the evdev route",
            Self::ScopedEvdev => "the application-scoped evdev route",
            Self::IbusOnly => "the IBus engine route",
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
pub(crate) fn select(
    enabled_units: &[&str],
    evdev_scoped: bool,
    ibus_engine_selected: bool,
) -> Selection {
    let enabled = TOPOLOGY_UNITS
        .iter()
        .copied()
        .filter(|unit| enabled_units.contains(unit))
        .collect::<Vec<_>>();
    match enabled.as_slice() {
        // An installed engine is only a capability. The live selected engine
        // is the user's current capture route and is required for IBus-only
        // installations that have no companion service to identify it.
        [] if ibus_engine_selected => Selection::One(Topology::IbusOnly),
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

/// Read the output choice written by setup for wayexpand-evdev.service.
/// An absent or empty value means that systemd should use the automatically
/// selected backend; a named value is an explicit persistent route choice.
pub(crate) fn configured_evdev_output_backend() -> Result<Option<String>> {
    let Some(config_home) = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    else {
        return Ok(None);
    };
    let path = config_home
        .join("systemd/user/wayexpand-evdev.service.d")
        .join("20-output-backend.conf");
    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    evdev_output_backend_from_drop_in(&contents)
}

fn evdev_output_backend_from_drop_in(contents: &str) -> Result<Option<String>> {
    let mut selected = None;
    for line in contents.lines().map(str::trim) {
        let Some(value) = line.strip_prefix("Environment=WAYEXPAND_BACKEND=") else {
            continue;
        };
        let value = value.trim_matches('"');
        if value.is_empty() {
            selected = None;
            continue;
        }
        if !matches!(value, "libei" | "wlroots" | "uinput" | "xtest") {
            anyhow::bail!("unknown persisted evdev output backend in setup drop-in");
        }
        selected = Some(value.to_owned());
    }
    Ok(selected)
}

/// How a topology is judged ready. IBus capture is evaluated independently
/// from its optional output/capture companion.
pub(crate) enum ReadinessCheck {
    Route(crate::setup_service::ExpectedSetupRoute),
    Ibus {
        companion: Option<UserService>,
        last_engine_check: Option<(std::time::Instant, Option<String>)>,
    },
}

impl ReadinessCheck {
    pub(crate) fn for_topology(topology: Topology) -> Result<Self> {
        Ok(match topology {
            Topology::InputMethod => {
                Self::Route(crate::setup::expected_setup_route("input-method")?)
            }
            Topology::GlobalEvdev => {
                let backend = configured_evdev_output_backend()?;
                Self::Route(crate::setup::expected_setup_route_with_backend(
                    "evdev",
                    backend.as_deref(),
                )?)
            }
            Topology::ScopedEvdev => Self::Ibus {
                companion: Some(UserService::Evdev),
                last_engine_check: None,
            },
            Topology::IbusOnly => Self::Ibus {
                companion: None,
                last_engine_check: None,
            },
            Topology::IbusWithControl => Self::Ibus {
                companion: Some(UserService::Control),
                last_engine_check: None,
            },
        })
    }

    pub(crate) fn poll(&mut self, response: Option<&str>) -> ReadinessPoll<()> {
        let status = response.map(wayexpand_core::DaemonStatus::parse);
        let authorization_required = status
            .as_ref()
            .is_some_and(crate::setup_service::status_awaits_authorization);
        match self {
            Self::Route(expected) => {
                let Some(status) = status.as_ref() else {
                    return ReadinessPoll::Waiting {
                        reason: "the daemon did not answer".into(),
                        authorization_required: false,
                    };
                };
                match crate::setup_service::assess_route_status(status, expected) {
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
            Self::Ibus {
                companion,
                last_engine_check,
            } => {
                let scope_wait = if let Some(service) = companion {
                    let Some(response) = response else {
                        return ReadinessPoll::Waiting {
                            reason: "the companion daemon did not answer".into(),
                            authorization_required: false,
                        };
                    };
                    let json = match crate::doctor::status::status_as_json(response) {
                        Ok(json) => json,
                        Err(error) => {
                            return ReadinessPoll::Waiting {
                                reason: error.to_string(),
                                authorization_required,
                            }
                        }
                    };
                    match crate::setup_ibus::companion_readiness(*service, &json) {
                        RouteReadiness::Ready { .. } => false,
                        RouteReadiness::AwaitingCompatibleApplication { .. } => true,
                        RouteReadiness::ConnectedButBlocked {
                            reason,
                            remediation,
                        } => return ReadinessPoll::GaveUp(format!("{reason}; {remediation}")),
                        RouteReadiness::Waiting { reason, .. } => {
                            return ReadinessPoll::Waiting {
                                reason,
                                authorization_required,
                            }
                        }
                    }
                } else {
                    false
                };

                // The IBus diagnostics run a small set of bounded desktop
                // queries. Cache their result briefly instead of invoking
                // them at the service poll rate.
                let refresh = last_engine_check.as_ref().is_none_or(|(checked, _)| {
                    checked.elapsed() >= std::time::Duration::from_secs(2)
                });
                if refresh {
                    let error = crate::setup_ibus::ibus_engine_readiness_error(
                        &wayexpand_backend_ibus::chain::diagnose(),
                    );
                    *last_engine_check = Some((std::time::Instant::now(), error));
                }
                if let Some((_, Some(reason))) = last_engine_check {
                    return ReadinessPoll::Waiting {
                        reason: reason.clone(),
                        authorization_required: false,
                    };
                }
                if scope_wait {
                    println!("WayExpand is connected. Open one of your configured applications to test your first expansion.");
                }
                ReadinessPoll::Ready(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_evdev_output_selection_is_read_without_guessing() {
        assert_eq!(
            evdev_output_backend_from_drop_in("[Service]\n").unwrap(),
            None
        );
        assert_eq!(
            evdev_output_backend_from_drop_in("[Service]\nEnvironment=WAYEXPAND_BACKEND=uinput\n")
                .unwrap(),
            Some("uinput".into())
        );
        assert_eq!(
            evdev_output_backend_from_drop_in(
                "[Service]\nEnvironment=WAYEXPAND_BACKEND=uinput\nEnvironment=WAYEXPAND_BACKEND=\n"
            )
            .unwrap(),
            None,
            "the later empty assignment restores automatic selection"
        );
        assert!(evdev_output_backend_from_drop_in(
            "[Service]\nEnvironment=WAYEXPAND_BACKEND=unknown\n"
        )
        .is_err());
    }

    #[test]
    fn expected_login_route_keeps_persisted_uinput_selection() {
        // Route identity is a pure function of the configured output and the
        // session capabilities observed at setup. Keep this fixture explicit
        // so the test does not depend on the CI runner exposing /dev/input.
        let capabilities = wayexpand_backend_selection::Capabilities {
            compositor: wayexpand_backend_selection::Compositor::Sway,
            has_dev_input: true,
            has_virtual_keyboard: true,
            ..Default::default()
        };
        let expected =
            crate::setup::expected_setup_route_for("evdev", &capabilities, Some("uinput")).unwrap();
        assert_eq!(expected.source, "evdev");
        assert_eq!(expected.backend, "uinput");
        assert_eq!(expected.route_id, "evdev-uinput");
    }

    #[test]
    fn the_test_harness_is_never_an_onboarding_route() {
        assert_eq!(
            select(&["wayexpand.service"], false, false),
            Selection::None
        );
        assert_eq!(
            select(
                &["wayexpand.service", "wayexpand-control.service"],
                false,
                false
            ),
            Selection::One(Topology::IbusWithControl)
        );
    }

    #[test]
    fn each_setup_route_selects_its_topology() {
        assert_eq!(
            select(&["wayexpand-input-method.service"], false, false),
            Selection::One(Topology::InputMethod)
        );
        assert_eq!(
            select(&["wayexpand-evdev.service"], false, false),
            Selection::One(Topology::GlobalEvdev)
        );
        assert_eq!(
            select(&["wayexpand-evdev.service"], true, false),
            Selection::One(Topology::ScopedEvdev)
        );
        // GNOME/KDE IBus setup enables only the control companion.
        let ibus = select(&["wayexpand-control.service"], false, false);
        assert_eq!(ibus, Selection::One(Topology::IbusWithControl));
        assert_eq!(
            Topology::IbusWithControl.unit(),
            Some("wayexpand-control.service")
        );
        assert_eq!(
            select(
                &["wayexpand-control.service", "wayexpand-evdev.service"],
                true,
                false
            ),
            Selection::Ambiguous
        );
        assert_eq!(select(&[], true, false), Selection::None);
        let ibus_only = ReadinessCheck::for_topology(Topology::IbusOnly).unwrap();
        assert!(matches!(
            ibus_only,
            ReadinessCheck::Ibus {
                companion: None,
                ..
            }
        ));
        assert_eq!(select(&[], false, true), Selection::One(Topology::IbusOnly));
        assert_eq!(Topology::IbusOnly.unit(), None);
    }

    #[test]
    fn an_unselected_ibus_engine_does_not_select_a_route() {
        assert_eq!(select(&[], false, false), Selection::None);
    }

    #[test]
    fn a_companion_is_ready_only_by_the_companion_checks() {
        let mut check = ReadinessCheck::Ibus {
            companion: Some(UserService::Control),
            last_engine_check: None,
        };
        // A different route's daemon (input method) does not satisfy the
        // IBus control companion's checks.
        let other = format!(
            "running\nstatus_schema={}\nsource=input-method\nbackend=input-method-v2\nstate=connected\nroute_available=true\n",
            wayexpand_core::CONTROL_STATUS_SCHEMA
        );
        assert!(matches!(
            check.poll(Some(&other)),
            ReadinessPoll::Waiting { .. }
        ));
    }
}
