//! Reading the X11 `CLIPBOARD` selection for the `{{clipboard}}` variable.
//!
//! The reader asks the selection owner to convert `CLIPBOARD` to
//! `UTF8_STRING` into a property on a private, never-mapped window, as any
//! X11 paste does, and reads it back. Large transfers use the ICCCM `INCR`
//! protocol. Every step is bounded by the caller's deadline and byte limit;
//! an empty clipboard, an owner that refuses `UTF8_STRING`, invalid UTF-8,
//! oversized text or a timeout all give no text, so the snippet fails
//! closed.
//!
//! The X11 calls themselves (connecting, and the replies to requests) can
//! block if the X server stops answering, so the read runs on its own
//! thread and the caller stops waiting at the deadline. At most
//! `MAX_READS_IN_FLIGHT` such threads exist; while that many are stuck, a
//! new read gives no text at once instead of starting another.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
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
    if READS_IN_FLIGHT.fetch_add(1, Ordering::AcqRel) >= MAX_READS_IN_FLIGHT {
        READS_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
        return Ok(None);
    }
    let in_flight = InFlight;
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("wayexpand-x11-clipboard".into())
        .spawn(move || {
            let _in_flight = in_flight;
            let _ = sender.send(read_clipboard_now(deadline, max_bytes));
        })
        .map_err(|error| {
            X11Error::Protocol(format!("cannot start the clipboard reader: {error}"))
        })?;
    match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(result) => result,
        // No answer in time, or the reader died: no text.
        Err(_) => Ok(None),
    }
}

/// Reader threads that have not finished, including ones the X server
/// left blocked after their caller gave up.
static READS_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
const MAX_READS_IN_FLIGHT: usize = 2;

/// Counts one reader thread in `READS_IN_FLIGHT` until it ends, however
/// it ends.
struct InFlight;

impl Drop for InFlight {
    fn drop(&mut self) {
        READS_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The next event, or `None` once `deadline` has passed, checked before
/// each event so a steady stream of unrelated events cannot outlast it.
fn event_before(conn: &RustConnection, deadline: Instant) -> Result<Option<Event>, X11Error> {
    if Instant::now() >= deadline {
        return Ok(None);
    }
    next_event(conn, deadline)
}

fn read_clipboard_now(deadline: Instant, max_bytes: usize) -> Result<Option<String>, X11Error> {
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
            match event_before(self.conn, deadline)? {
                None => return Ok(None),
                Some(Event::SelectionNotify(notify))
                    if notify.requestor == self.window && notify.selection == self.clipboard =>
                {
                    // A refusal, or an answer to some other request: the
                    // text must be UTF8_STRING in the property asked for.
                    if notify.property != self.property || notify.target != self.utf8 {
                        return Ok(None);
                    }
                    break;
                }
                Some(_) => {}
            }
        }
        let bytes = match self.take_property(max_bytes, true)? {
            Taken::Value(bytes) => bytes,
            Taken::Incr => match self.read_incr(deadline, max_bytes)? {
                Some(bytes) => bytes,
                None => return Ok(None),
            },
            Taken::Unusable => return Ok(None),
        };
        Ok(String::from_utf8(bytes).ok())
    }

    /// Read and delete the transfer property. `INCR` is accepted only when
    /// `incr_allowed` (the first reply, not a chunk), and only with a valid
    /// size that fits `max_bytes`: the size is a lower bound on the text.
    fn take_property(&self, max_bytes: usize, incr_allowed: bool) -> Result<Taken, X11Error> {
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
            let size = reply.value32().and_then(|mut values| values.next());
            let valid = incr_allowed
                && reply.value.len() == 4
                && size
                    .is_some_and(|size| usize::try_from(size).is_ok_and(|size| size <= max_bytes));
            return Ok(if valid { Taken::Incr } else { Taken::Unusable });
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
            let event = match event_before(self.conn, deadline)? {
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
            match self.take_property(max_bytes - text.len(), false)? {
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

/// How the test clipboard owner behaves, including the ways a real owner
/// can fail a paste.
#[doc(hidden)]
#[derive(Debug, Clone, Default)]
pub struct TestClipboardOwner {
    /// Answer `UTF8_STRING` with the ICCCM `INCR` protocol in chunks of
    /// this many bytes.
    pub incr_chunk: Option<usize>,
    /// Refuse the conversion.
    pub refuse: bool,
    /// Never answer a request.
    pub silent: bool,
    /// Stop sending `INCR` chunks after this many, and keep the selection.
    pub stall_after_chunks: Option<usize>,
    /// Disconnect from the X server after this many `INCR` chunks.
    pub exit_after_chunks: Option<usize>,
}

/// Own `CLIPBOARD` with `text` (any bytes, so invalid UTF-8 can be served)
/// and serve it as `owner` says until `deadline` or until another client
/// takes the selection. For tests and the X11 end-to-end harness;
/// production code never owns the clipboard.
#[doc(hidden)]
pub fn serve_clipboard_for_tests(
    text: &[u8],
    deadline: Instant,
    owner: &TestClipboardOwner,
) -> Result<(), X11Error> {
    let incr_chunk = owner.incr_chunk;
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
            Some(Event::SelectionRequest(_)) if owner.silent => {}
            Some(Event::SelectionRequest(request)) => {
                let property = if request.property == NONE {
                    request.target
                } else {
                    request.property
                };
                let answered = if request.target == utf8 && owner.refuse {
                    NONE
                } else if request.target == utf8 && incr_chunk.is_some() {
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
                        text,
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
                if answered != NONE && request.target == utf8 && incr_chunk.is_some() {
                    match send_incr(
                        &conn,
                        request.requestor,
                        property,
                        utf8,
                        text,
                        owner,
                        deadline,
                    )? {
                        IncrEnd::Finished => {}
                        IncrEnd::Exit => return Ok(()),
                        IncrEnd::Stall => {
                            // Keep the selection without sending more.
                            while next_event(&conn, deadline)?.is_some() {}
                            return Ok(());
                        }
                    }
                }
            }
            Some(_) => {}
        }
    }
}

enum IncrEnd {
    Finished,
    Stall,
    Exit,
}

fn send_incr(
    conn: &RustConnection,
    requestor: u32,
    property: u32,
    utf8: u32,
    text: &[u8],
    owner: &TestClipboardOwner,
    deadline: Instant,
) -> Result<IncrEnd, X11Error> {
    let mut chunks = text.chunks(owner.incr_chunk.unwrap_or(4096).max(1));
    let mut sent = 0usize;
    let mut finished = false;
    while !finished {
        if owner.stall_after_chunks == Some(sent) {
            return Ok(IncrEnd::Stall);
        }
        if owner.exit_after_chunks == Some(sent) {
            return Ok(IncrEnd::Exit);
        }
        match next_event(conn, deadline)? {
            None => return Ok(IncrEnd::Finished),
            Some(Event::PropertyNotify(notify))
                if notify.window == requestor
                    && notify.atom == property
                    && notify.state == Property::DELETE =>
            {
                let next = chunks.next().unwrap_or_default();
                finished = next.is_empty();
                conn.change_property8(PropMode::REPLACE, requestor, property, utf8, next)?;
                conn.flush()?;
                sent += 1;
            }
            Some(_) => {}
        }
    }
    Ok(IncrEnd::Finished)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn reads_beyond_the_in_flight_limit_give_no_text_at_once() {
        // As if the X server had left the maximum number of readers blocked.
        READS_IN_FLIGHT.fetch_add(MAX_READS_IN_FLIGHT, Ordering::AcqRel);
        let started = Instant::now();
        let result = read_clipboard(started + Duration::from_secs(5), 1024);
        READS_IN_FLIGHT.fetch_sub(MAX_READS_IN_FLIGHT, Ordering::AcqRel);
        assert!(matches!(result, Ok(None)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
