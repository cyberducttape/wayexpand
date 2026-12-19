//! Reading the X11 `CLIPBOARD` selection for the `{{clipboard}}` variable.
//!
//! The reader asks the selection owner to convert `CLIPBOARD` to
//! `UTF8_STRING` into a property on a private, never-mapped window, as any
//! X11 paste does, and reads it back. Large transfers use the ICCCM `INCR`
//! protocol. Every step is bounded by the caller's deadline and byte limit;
//! an empty clipboard, an owner that refuses `UTF8_STRING`, invalid UTF-8,
//! oversized text or a timeout all give no text, so the snippet fails
//! closed.

use std::time::Instant;

use x11rb::{
    connection::Connection as _,
    protocol::{
        xproto::{
            AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Property,
            WindowClass,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    CURRENT_TIME, NONE,
};

use crate::{connect, intern, next_event, X11Error};

/// Read the clipboard as UTF-8 text. `Ok(None)` means there is no usable
/// text: no owner, a refused conversion, invalid UTF-8, more than
/// `max_bytes`, or no answer before `deadline`.
pub fn read_clipboard(deadline: Instant, max_bytes: usize) -> Result<Option<String>, X11Error> {
    let (conn, screen) = connect(None)?;
    let reader = Reader::new(&conn, screen)?;
    let result = reader.read(deadline, max_bytes);
    let _ = conn.destroy_window(reader.window);
    let _ = conn.flush();
    result
}

struct Reader<'a> {
    conn: &'a RustConnection,
    window: u32,
    clipboard: u32,
    utf8: u32,
    incr: u32,
    property: u32,
}

impl<'a> Reader<'a> {
    fn new(conn: &'a RustConnection, screen: usize) -> Result<Self, X11Error> {
        let root = conn.setup().roots[screen].root;
        let window = conn
            .generate_id()
            .map_err(|error| X11Error::Protocol(error.to_string()))?;
        conn.create_window(
            0,
            window,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?
        .check()?;
        Ok(Self {
            conn,
            window,
            clipboard: intern(conn, "CLIPBOARD")?,
            utf8: intern(conn, "UTF8_STRING")?,
            incr: intern(conn, "INCR")?,
            property: intern(conn, "WAYEXPAND_CLIPBOARD")?,
        })
    }

    fn read(&self, deadline: Instant, max_bytes: usize) -> Result<Option<String>, X11Error> {
        let owner = self
            .conn
            .get_selection_owner(self.clipboard)?
            .reply()?
            .owner;
        if owner == NONE {
            return Ok(None);
        }
        self.conn.convert_selection(
            self.window,
            self.clipboard,
            self.utf8,
            self.property,
            CURRENT_TIME,
        )?;
        self.conn.flush()?;
        loop {
            match next_event(self.conn, deadline)? {
                None => return Ok(None),
                Some(Event::SelectionNotify(notify))
                    if notify.requestor == self.window && notify.selection == self.clipboard =>
                {
                    if notify.property == NONE {
                        return Ok(None);
                    }
                    break;
                }
                Some(_) => {}
            }
        }
        let bytes = match self.take_property(max_bytes)? {
            Taken::Value(bytes) => bytes,
            Taken::Incr => match self.read_incr(deadline, max_bytes)? {
                Some(bytes) => bytes,
                None => return Ok(None),
            },
            Taken::Unusable => return Ok(None),
        };
        Ok(String::from_utf8(bytes).ok())
    }

    /// Read and delete the transfer property.
    fn take_property(&self, max_bytes: usize) -> Result<Taken, X11Error> {
        // Lengths are in 32-bit units; one more than the limit tells an
        // oversized value from one exactly at it.
        let long_length = u32::try_from(max_bytes / 4 + 1).unwrap_or(u32::MAX);
        let reply = self
            .conn
            .get_property(
                true,
                self.window,
                self.property,
                AtomEnum::ANY,
                0,
                long_length,
            )?
            .reply()?;
        if reply.type_ == self.incr {
            return Ok(Taken::Incr);
        }
        if reply.type_ != self.utf8
            || reply.format != 8
            || reply.bytes_after > 0
            || reply.value.len() > max_bytes
        {
            return Ok(Taken::Unusable);
        }
        Ok(Taken::Value(reply.value))
    }

    /// ICCCM incremental transfer: the owner writes one chunk at a time,
    /// each after the previous one is deleted, and ends with a zero-length
    /// chunk. Reading the `INCR` property above deleted it, which starts
    /// the transfer.
    fn read_incr(&self, deadline: Instant, max_bytes: usize) -> Result<Option<Vec<u8>>, X11Error> {
        let mut text = Vec::new();
        loop {
            let event = match next_event(self.conn, deadline)? {
                None => return Ok(None),
                Some(event) => event,
            };
            let Event::PropertyNotify(notify) = event else {
                continue;
            };
            if notify.window != self.window
                || notify.atom != self.property
                || notify.state != Property::NEW_VALUE
            {
                continue;
            }
            match self.take_property(max_bytes - text.len())? {
                Taken::Value(chunk) if chunk.is_empty() => return Ok(Some(text)),
                Taken::Value(chunk) => text.extend_from_slice(&chunk),
                Taken::Incr | Taken::Unusable => return Ok(None),
            }
        }
    }
}

enum Taken {
    Value(Vec<u8>),
    Incr,
    Unusable,
}

/// Own `CLIPBOARD` with `text` and serve it until `deadline` or until
/// another client takes the selection. With `incr_chunk`, `UTF8_STRING`
/// requests are answered with the ICCCM `INCR` protocol in chunks of that
/// many bytes. For tests and the X11 end-to-end harness; production code
/// never owns the clipboard.
#[doc(hidden)]
pub fn serve_clipboard_for_tests(
    text: &str,
    deadline: Instant,
    incr_chunk: Option<usize>,
) -> Result<(), X11Error> {
    let (conn, screen) = connect(None)?;
    let root = conn.setup().roots[screen].root;
    let window = conn
        .generate_id()
        .map_err(|error| X11Error::Protocol(error.to_string()))?;
    conn.create_window(
        0,
        window,
        root,
        -1,
        -1,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new(),
    )?
    .check()?;
    let clipboard = intern(&conn, "CLIPBOARD")?;
    let utf8 = intern(&conn, "UTF8_STRING")?;
    let targets = intern(&conn, "TARGETS")?;
    let incr = intern(&conn, "INCR")?;
    conn.set_selection_owner(window, clipboard, CURRENT_TIME)?;
    conn.flush()?;
    if conn.get_selection_owner(clipboard)?.reply()?.owner != window {
        return Err(X11Error::Protocol("could not own CLIPBOARD".into()));
    }
    loop {
        match next_event(&conn, deadline)? {
            None => return Ok(()),
            Some(Event::SelectionClear(_)) => return Ok(()),
            Some(Event::SelectionRequest(request)) => {
                let property = if request.property == NONE {
                    request.target
                } else {
                    request.property
                };
                let answered = if request.target == utf8 && incr_chunk.is_some() {
                    // Announce the size, then send chunks as the requestor
                    // deletes each one.
                    conn.change_window_attributes(
                        request.requestor,
                        &x11rb::protocol::xproto::ChangeWindowAttributesAux::new()
                            .event_mask(EventMask::PROPERTY_CHANGE),
                    )?;
                    conn.change_property32(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        incr,
                        &[u32::try_from(text.len()).unwrap_or(u32::MAX)],
                    )?;
                    property
                } else if request.target == utf8 {
                    conn.change_property8(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        utf8,
                        text.as_bytes(),
                    )?;
                    property
                } else if request.target == targets {
                    conn.change_property32(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        AtomEnum::ATOM,
                        &[targets, utf8],
                    )?;
                    property
                } else {
                    NONE
                };
                let notify = x11rb::protocol::xproto::SelectionNotifyEvent {
                    response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: request.time,
                    requestor: request.requestor,
                    selection: request.selection,
                    target: request.target,
                    property: answered,
                };
                conn.send_event(false, request.requestor, EventMask::NO_EVENT, notify)?;
                conn.flush()?;
                if let (Some(chunk), true) = (incr_chunk, request.target == utf8) {
                    send_incr(
                        &conn,
                        request.requestor,
                        property,
                        utf8,
                        text,
                        chunk,
                        deadline,
                    )?;
                }
            }
            Some(_) => {}
        }
    }
}

fn send_incr(
    conn: &RustConnection,
    requestor: u32,
    property: u32,
    utf8: u32,
    text: &str,
    chunk: usize,
    deadline: Instant,
) -> Result<(), X11Error> {
    let mut chunks = text.as_bytes().chunks(chunk.max(1));
    let mut finished = false;
    while !finished {
        match next_event(conn, deadline)? {
            None => return Ok(()),
            Some(Event::PropertyNotify(notify))
                if notify.window == requestor
                    && notify.atom == property
                    && notify.state == Property::DELETE =>
            {
                let next = chunks.next().unwrap_or_default();
                finished = next.is_empty();
                conn.change_property8(PropMode::REPLACE, requestor, property, utf8, next)?;
                conn.flush()?;
            }
            Some(_) => {}
        }
    }
    Ok(())
}
