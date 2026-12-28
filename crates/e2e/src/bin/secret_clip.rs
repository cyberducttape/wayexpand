//! Own the session clipboard the way a password manager does: offer a text
//! payload together with KDE's `x-kde-passwordManagerHint`, and keep serving
//! it until another client replaces the selection.
//!
//! Usage: `wx-e2e-secret-clip TEXT`. Exits 0 once the selection is replaced,
//! which is how an e2e scenario observes that WayExpand took it over.
//!
//! `wx-e2e-secret-clip --list-types` prints the MIME types of the current
//! selection, one per line, and nothing when the clipboard is empty. It
//! reads them over ext-data-control and creates no surface. wl-paste 2.2
//! does not use ext-data-control and maps a toplevel window to read the
//! clipboard on KWin, which moves keyboard focus away from the window a
//! scenario is about to type into.
//!
//! `wx-e2e-secret-clip --read` prints the selection's plain text the same
//! way, also without a surface, and nothing when there is no text.

use std::io::{Read, Write};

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
    /// `--list-types`: keep offers and record the selection's types.
    listing: bool,
    offer_types: std::collections::HashMap<wayland_client::backend::ObjectId, Vec<String>>,
    /// `--read`: the offers themselves, to receive the selection's text.
    offers: std::collections::HashMap<wayland_client::backend::ObjectId, ExtDataControlOfferV1>,
    selection: Option<Option<wayland_client::backend::ObjectId>>,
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
                let mut file = std::fs::File::from(fd);
                let _ = file.write_all(payload);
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
        if let ext_data_control_device_v1::Event::Selection { id } = event {
            state.selection = Some(id.map(|offer| wayland_client::Proxy::id(&offer)));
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
        if !state.listing {
            // Other clients' offers are not read; release them.
            offer.destroy();
            return;
        }
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            state
                .offers
                .entry(wayland_client::Proxy::id(offer))
                .or_insert_with(|| offer.clone());
            state
                .offer_types
                .entry(wayland_client::Proxy::id(offer))
                .or_default()
                .push(mime_type);
        }
    }
}

wayland_client::delegate_noop!(State: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(State: ignore ExtDataControlManagerV1);

/// Exit status when the compositor lacks `ext_data_control_manager_v1` (or
/// a seat): the only failure after which scripts may use wl-clipboard,
/// which maps a surface and moves keyboard focus on KWin.
const UNSUPPORTED_EXIT: i32 = 3;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(text), None) = (args.next(), args.next()) else {
        bail!("usage: wx-e2e-secret-clip TEXT | --list-types | --read");
    };
    let reading = text == "--read";
    let listing = text == "--list-types" || reading;
    let connection = Connection::connect_to_env().context("no Wayland display")?;
    let mut queue = connection.new_event_queue();
    let handle = queue.handle();
    connection.display().get_registry(&handle, ());
    let mut state = State {
        text,
        listing,
        ..State::default()
    };
    queue.roundtrip(&mut state)?;
    let (Some(seat), Some(manager)) = (state.seat.clone(), state.manager.clone()) else {
        // A distinct status, so scripts fall back to wl-clipboard only where
        // the protocol is missing, never after a transient failure.
        eprintln!("the compositor offers no wl_seat or ext_data_control_manager_v1");
        std::process::exit(UNSUPPORTED_EXIT);
    };
    let device = manager.get_data_device(&seat, &handle, ());
    if listing {
        // The device announces the current selection (data_offer, its
        // offer events, then selection) right after it is created.
        queue.roundtrip(&mut state)?;
        queue.roundtrip(&mut state)?;
        let Some(selection) = state.selection.take() else {
            bail!("the compositor did not report the current selection");
        };
        if reading {
            let offer = selection.as_ref().and_then(|id| {
                let types = state.offer_types.get(id)?;
                let mime_type = TEXT_TYPES
                    .iter()
                    .find(|wanted| types.iter().any(|offered| offered == *wanted))?;
                Some((state.offers.get(id)?.clone(), *mime_type))
            });
            if let Some((offer, mime_type)) = offer {
                let (mut reader, writer) = std::io::pipe()?;
                offer.receive(mime_type.to_owned(), std::os::fd::AsFd::as_fd(&writer));
                connection.flush()?;
                drop(writer);
                let mut text = Vec::new();
                reader.read_to_end(&mut text)?;
                std::io::stdout().lock().write_all(&text)?;
            }
            device.destroy();
            return Ok(());
        }
        let types = selection
            .and_then(|id| state.offer_types.remove(&id))
            .unwrap_or_default();
        let mut stdout = std::io::stdout().lock();
        for mime_type in types {
            writeln!(stdout, "{mime_type}")?;
        }
        device.destroy();
        return Ok(());
    }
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
