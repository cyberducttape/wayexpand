//! Seed and inspect the session clipboard or primary selection with any
//! MIME types, over ext-data-control and without a surface (so reading
//! never moves keyboard focus away from the window a scenario types into).
//!
//! ```text
//! wx-e2e-clip [--primary] offer TYPE=FILE...
//!     Own the selection, offering each TYPE with FILE's bytes. Prints
//!     "ready" once the selection is set and exits 0 when another client
//!     replaces it.
//!     FILE is everything after the last `=`, since a TYPE such as
//!     `text/plain;charset=utf-8` can contain one.
//! wx-e2e-clip [--primary] types
//!     Print the selection's MIME types, one per line; nothing when empty.
//! wx-e2e-clip [--primary] read TYPE
//!     Write the selection's TYPE bytes to stdout; nothing when the
//!     selection does not offer TYPE.
//! wx-e2e-clip [--primary] clear
//!     Clear the selection.
//! ```
//!
//! Exits with status 3 when the compositor lacks ext-data-control.

use std::collections::HashMap;
use std::io::{Read, Write};

use anyhow::{bail, Context, Result};
use wayland_client::{
    backend::ObjectId,
    protocol::{wl_registry, wl_seat},
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

#[derive(Default)]
struct State {
    seat: Option<wl_seat::WlSeat>,
    manager: Option<ExtDataControlManagerV1>,
    /// `offer`: what to send for each type.
    payloads: Vec<(String, Vec<u8>)>,
    cancelled: bool,
    offers: HashMap<ObjectId, (ExtDataControlOfferV1, Vec<String>)>,
    selection: Option<Option<ObjectId>>,
    primary_selection: Option<Option<ObjectId>>,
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
                if let Some((_, payload)) = state
                    .payloads
                    .iter()
                    .find(|(offered, _)| *offered == mime_type)
                {
                    let _ = std::fs::File::from(fd).write_all(payload);
                }
            }
            ext_data_control_source_v1::Event::Cancelled => state.cancelled = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::Selection { id } => {
                state.selection = Some(id.map(|offer| offer.id()));
            }
            ext_data_control_device_v1::Event::PrimarySelection { id } => {
                state.primary_selection = Some(id.map(|offer| offer.id()));
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(State, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for State {
    fn event(
        state: &mut Self,
        offer: &ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            state
                .offers
                .entry(offer.id())
                .or_insert_with(|| (offer.clone(), Vec::new()))
                .1
                .push(mime_type);
        }
    }
}

wayland_client::delegate_noop!(State: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(State: ignore ExtDataControlManagerV1);

const USAGE: &str = "usage: wx-e2e-clip [--primary] offer TYPE=FILE... | types | read TYPE";

/// Exit status when the compositor lacks `ext_data_control_manager_v1` (or
/// a seat): the only failure after which scripts may use wl-clipboard,
/// which maps a surface and moves keyboard focus on KWin.
const UNSUPPORTED_EXIT: i32 = 3;

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let primary = args.first().is_some_and(|arg| arg == "--primary");
    if primary {
        args.remove(0);
    }
    let Some(command) = args.first().cloned() else {
        bail!(USAGE);
    };
    let operands = &args[1..];
    let mut state = State::default();
    match (command.as_str(), operands.len()) {
        ("offer", 1..) => {
            for operand in operands {
                let Some((mime_type, path)) = operand.rsplit_once('=') else {
                    bail!(USAGE);
                };
                let payload = std::fs::read(path).with_context(|| format!("reading {path}"))?;
                state.payloads.push((mime_type.to_owned(), payload));
            }
        }
        ("types", 0) | ("read", 1) | ("clear", 0) => {}
        _ => bail!(USAGE),
    }

    let connection = Connection::connect_to_env().context("no Wayland display")?;
    let mut queue = connection.new_event_queue();
    let handle = queue.handle();
    connection.display().get_registry(&handle, ());
    queue.roundtrip(&mut state)?;
    let (Some(seat), Some(manager)) = (state.seat.clone(), state.manager.clone()) else {
        // A distinct status, so scripts fall back to wl-clipboard only where
        // the protocol is missing, never after a transient failure.
        eprintln!("the compositor offers no wl_seat or ext_data_control_manager_v1");
        std::process::exit(UNSUPPORTED_EXIT);
    };
    let device = manager.get_data_device(&seat, &handle, ());

    if command == "clear" {
        if primary {
            device.set_primary_selection(None);
        } else {
            device.set_selection(None);
        }
        queue.roundtrip(&mut state)?;
        device.destroy();
        connection.flush()?;
        return Ok(());
    }

    if command == "offer" {
        let source = manager.create_data_source(&handle, ());
        for (mime_type, _) in &state.payloads {
            source.offer(mime_type.clone());
        }
        if primary {
            device.set_primary_selection(Some(&source));
        } else {
            device.set_selection(Some(&source));
        }
        queue.roundtrip(&mut state)?;
        println!("ready");
        std::io::stdout().flush()?;
        while !state.cancelled {
            queue.blocking_dispatch(&mut state)?;
        }
        source.destroy();
        device.destroy();
        return Ok(());
    }

    // The device announces the current selections (data_offer, its offer
    // events, then selection and primary_selection) right after creation.
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;
    let selection = if primary {
        state.primary_selection.take()
    } else {
        state.selection.take()
    };
    let Some(selection) = selection else {
        bail!("the compositor did not report the current selection");
    };
    let current = selection.and_then(|id| state.offers.remove(&id));
    let mut stdout = std::io::stdout().lock();
    if command == "types" {
        for mime_type in current.map(|(_, types)| types).unwrap_or_default() {
            writeln!(stdout, "{mime_type}")?;
        }
    } else if let Some((offer, types)) = current {
        let wanted = &operands[0];
        if types.iter().any(|offered| offered == wanted) {
            let (mut reader, writer) = std::io::pipe()?;
            offer.receive(wanted.clone(), std::os::fd::AsFd::as_fd(&writer));
            connection.flush()?;
            drop(writer);
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes)?;
            stdout.write_all(&bytes)?;
        }
    }
    device.destroy();
    Ok(())
}
