//! `wx-e2e-wlr-activate APP_ID`
//!
//! Test helper for nested wlroots harnesses without a focus command (labwc):
//! asks the compositor to activate the one toplevel whose app ID is APP_ID,
//! through `wlr-foreign-toplevel-management`. Exits non-zero when no
//! window, or more than one, has that app ID.

use std::collections::HashMap;

use anyhow::{bail, Context, Result};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{
    delegate_noop, event_created_child, Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as handle, zwlr_foreign_toplevel_manager_v1 as manager,
};

#[derive(Default)]
struct State {
    globals: Vec<(u32, String, u32)>,
    toplevels: HashMap<u32, (handle::ZwlrForeignToplevelHandleV1, Option<String>)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface, version));
        }
    }
}

impl Dispatch<manager::ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &manager::ZwlrForeignToplevelManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let manager::Event::Toplevel { toplevel } = event {
            state
                .toplevels
                .insert(toplevel.id().protocol_id(), (toplevel, None));
        }
    }

    event_created_child!(State, manager::ZwlrForeignToplevelManagerV1, [
        manager::EVT_TOPLEVEL_OPCODE => (handle::ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<handle::ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &handle::ZwlrForeignToplevelHandleV1,
        event: handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = proxy.id().protocol_id();
        match event {
            handle::Event::AppId { app_id } => {
                if let Some(entry) = state.toplevels.get_mut(&id) {
                    entry.1 = Some(app_id);
                }
            }
            handle::Event::Closed => {
                state.toplevels.remove(&id);
            }
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);

fn main() -> Result<()> {
    let app_id = std::env::args()
        .nth(1)
        .context("usage: wx-e2e-wlr-activate APP_ID")?;
    let connection = Connection::connect_to_env().context("connect to Wayland")?;
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    let mut state = State::default();
    let registry = connection.display().get_registry(&qh, ());
    queue.roundtrip(&mut state).context("registry roundtrip")?;

    let global = |interface: &str| {
        state
            .globals
            .iter()
            .find(|(_, name, _)| name == interface)
            .map(|(name, _, version)| (*name, *version))
            .with_context(|| format!("the compositor does not offer {interface}"))
    };
    let (seat_name, _) = global("wl_seat")?;
    let (manager_name, manager_version) = global("zwlr_foreign_toplevel_manager_v1")?;
    let seat: wl_seat::WlSeat = registry.bind(seat_name, 1, &qh, ());
    let _manager: manager::ZwlrForeignToplevelManagerV1 =
        registry.bind(manager_name, manager_version.min(3), &qh, ());
    queue.roundtrip(&mut state).context("toplevel roundtrip")?;

    let mut matching = state
        .toplevels
        .values()
        .filter(|(_, id)| id.as_deref() == Some(app_id.as_str()));
    let (toplevel, _) = match (matching.next(), matching.next()) {
        (Some(only), None) => only,
        (None, _) => bail!("no toplevel has app ID {app_id}"),
        (Some(_), Some(_)) => bail!("more than one toplevel has app ID {app_id}"),
    };
    toplevel.activate(&seat);
    queue.roundtrip(&mut state).context("activate roundtrip")?;
    Ok(())
}
