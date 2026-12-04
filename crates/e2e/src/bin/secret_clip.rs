//! Own the session clipboard the way a password manager does: offer a text
//! payload together with KDE's `x-kde-passwordManagerHint`, and keep serving
//! it until another client replaces the selection.
//!
//! Usage: `wx-e2e-secret-clip TEXT`. Exits 0 once the selection is replaced,
//! which is how an e2e scenario observes that WayExpand took it over.

use std::io::Write;
use std::os::fd::OwnedFd;

use anyhow::{bail, Context, Result};
use wayland_client::{
    protocol::{wl_registry, wl_seat},
    Connection, Dispatch, QueueHandle,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

const TEXT_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];
const SECRET_HINT_TYPE: &str = "x-kde-passwordManagerHint";

#[derive(Default)]
struct State {
    seat: Option<wl_seat::WlSeat>,
    manager: Option<ExtDataControlManagerV1>,
    text: String,
    cancelled: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, 1, queue, ()));
                }
                "ext_data_control_manager_v1" => {
                    state.manager = Some(registry.bind(name, 1, queue, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                let payload: &[u8] = if mime_type == SECRET_HINT_TYPE {
                    b"secret"
                } else {
                    state.text.as_bytes()
                };
                let mut file = std::fs::File::from(OwnedFd::from(fd));
                let _ = file.write_all(payload);
            }
            ext_data_control_source_v1::Event::Cancelled => state.cancelled = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ExtDataControlDeviceV1,
        _: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }

    wayland_client::event_created_child!(State, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for State {
    fn event(
        _: &mut Self,
        offer: &ExtDataControlOfferV1,
        _: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Other clients' offers are not read; release them.
        offer.destroy();
    }
}

wayland_client::delegate_noop!(State: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(State: ignore ExtDataControlManagerV1);

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(text), None) = (args.next(), args.next()) else {
        bail!("usage: wx-e2e-secret-clip TEXT");
    };
    let connection = Connection::connect_to_env().context("no Wayland display")?;
    let mut queue = connection.new_event_queue();
    let handle = queue.handle();
    connection.display().get_registry(&handle, ());
    let mut state = State {
        text,
        ..State::default()
    };
    queue.roundtrip(&mut state)?;
    let (Some(seat), Some(manager)) = (state.seat.clone(), state.manager.clone()) else {
        bail!("the compositor offers no wl_seat or ext_data_control_manager_v1");
    };
    let device = manager.get_data_device(&seat, &handle, ());
    let source = manager.create_data_source(&handle, ());
    for mime_type in TEXT_TYPES {
        source.offer(mime_type.to_owned());
    }
    source.offer(SECRET_HINT_TYPE.to_owned());
    device.set_selection(Some(&source));
    queue.roundtrip(&mut state)?;
    println!("ready");
    while !state.cancelled {
        queue.blocking_dispatch(&mut state)?;
    }
    source.destroy();
    Ok(())
}
