//! `wx-e2e-cosmic-activate APP_ID`
//!
//! Test helper for the nested COSMIC harness: asks cosmic-comp to activate
//! the one toplevel whose app ID is APP_ID, through COSMIC's toplevel
//! management protocol (COSMIC has no command-line focus tool). Exits
//! non-zero when no window, or more than one, has that app ID.

use std::collections::HashMap;

use anyhow::{bail, Context, Result};
use wayexpand_backend_cosmic_window::protocol::{
    zcosmic_toplevel_handle_v1 as cosmic_handle, zcosmic_toplevel_info_v1 as cosmic_info,
};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{
    delegate_noop, event_created_child, Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as ext_handle, ext_foreign_toplevel_list_v1 as ext_list,
};

#[allow(
    missing_docs,
    non_upper_case_globals,
    non_snake_case,
    unused_imports,
    dead_code,
    clippy::all
)]
mod management {
    use wayexpand_backend_cosmic_window::protocol::workspace::*;
    use wayexpand_backend_cosmic_window::protocol::*;
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::ext::foreign_toplevel_list::v1::client::*;
    use wayland_protocols::ext::workspace::v1::client::*;

    pub mod __interfaces {
        use wayexpand_backend_cosmic_window::protocol::__interfaces::*;
        use wayexpand_backend_cosmic_window::protocol::workspace::__interfaces::*;
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::ext::foreign_toplevel_list::v1::client::__interfaces::*;
        use wayland_protocols::ext::workspace::v1::client::__interfaces::*;
        wayland_scanner::generate_interfaces!(
            "protocols/cosmic-toplevel-management-unstable-v1.xml"
        );
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("protocols/cosmic-toplevel-management-unstable-v1.xml");
}

use management::zcosmic_toplevel_manager_v1 as manager;

#[derive(Default)]
struct State {
    globals: Vec<(u32, String, u32)>,
    toplevels: HashMap<u32, (ext_handle::ExtForeignToplevelHandleV1, Option<String>)>,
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

impl Dispatch<ext_list::ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ext_list::ExtForeignToplevelListV1,
        event: ext_list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_list::Event::Toplevel { toplevel } = event {
            state
                .toplevels
                .insert(toplevel.id().protocol_id(), (toplevel, None));
        }
    }

    event_created_child!(State, ext_list::ExtForeignToplevelListV1, [
        ext_list::EVT_TOPLEVEL_OPCODE => (ext_handle::ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ext_handle::ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ext_handle::ExtForeignToplevelHandleV1,
        event: ext_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = handle.id().protocol_id();
        match event {
            ext_handle::Event::AppId { app_id } => {
                if let Some(entry) = state.toplevels.get_mut(&id) {
                    entry.1 = Some(app_id);
                }
            }
            ext_handle::Event::Closed => {
                state.toplevels.remove(&id);
            }
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore cosmic_info::ZcosmicToplevelInfoV1);
delegate_noop!(State: ignore cosmic_handle::ZcosmicToplevelHandleV1);
delegate_noop!(State: ignore manager::ZcosmicToplevelManagerV1);

fn main() -> Result<()> {
    let app_id = std::env::args()
        .nth(1)
        .context("usage: wx-e2e-cosmic-activate APP_ID")?;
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
    let (info_name, info_version) = global("zcosmic_toplevel_info_v1")?;
    let (list_name, _) = global("ext_foreign_toplevel_list_v1")?;
    let (manager_name, _) = global("zcosmic_toplevel_manager_v1")?;
    if info_version < 2 {
        bail!("zcosmic_toplevel_info_v1 version 2 or later is required");
    }
    let seat: wl_seat::WlSeat = registry.bind(seat_name, 1, &qh, ());
    let info: cosmic_info::ZcosmicToplevelInfoV1 =
        registry.bind(info_name, info_version.min(3), &qh, ());
    let _list: ext_list::ExtForeignToplevelListV1 = registry.bind(list_name, 1, &qh, ());
    let manager: manager::ZcosmicToplevelManagerV1 = registry.bind(manager_name, 1, &qh, ());
    queue.roundtrip(&mut state).context("toplevel roundtrip")?;
    queue.roundtrip(&mut state).context("toplevel roundtrip")?;

    let mut matching = state
        .toplevels
        .values()
        .filter(|(_, id)| id.as_deref() == Some(app_id.as_str()));
    let (handle, _) = match (matching.next(), matching.next()) {
        (Some(only), None) => only,
        (None, _) => bail!("no toplevel has app ID {app_id}"),
        (Some(_), Some(_)) => bail!("more than one toplevel has app ID {app_id}"),
    };
    let cosmic = info.get_cosmic_toplevel(handle, &qh, ());
    manager.activate(&cosmic, &seat);
    queue.roundtrip(&mut state).context("activate roundtrip")?;
    Ok(())
}
