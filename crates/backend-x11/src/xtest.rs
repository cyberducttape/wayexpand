//! Text output through the XTEST extension.
//!
//! Characters on the active layout are typed with their own keys (and
//! Shift or the level-3 key), computed from the same keymap raw capture
//! uses, under the server's current Caps Lock state. Any other character is
//! typed by giving a spare keycode (one with no symbols in the server's
//! mapping) that character's keysym for a while, as xdotool does. X clients
//! read a changed mapping lazily, after the key event, so a spare is not
//! given a new character until [`SPARE_REUSE_DELAY`] after its last key
//! press. Original rows are restored on drop only while the current row
//! still matches WayExpand's assignment. A forced process kill can bypass
//! cleanup and leave a temporary mapping until the X server resets.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use wayexpand_core::{InjectorCapabilities, InjectorError, OutputCheckpoint, TextInjector};
use x11rb::{
    connection::{Connection as _, RequestConnection as _, SequenceNumber},
    protocol::{
        xkb::{self, ConnectionExt as _},
        xproto::{self, ConnectionExt as _, ModMask, Window},
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};
use xkbcommon_rs::{xkb_state::KeyDirection, Keymap, State};

use crate::{
    connect,
    layout::{compile_snapshot, keycode_of, CapsLockMismatch},
    X11Error, X11LayoutSnapshot,
};

pub const BACKEND_NAME: &str = "xtest";
const MAX_TEXT_CHARS: usize = 512;
/// How long a spare keycode keeps its character after its last use before
/// it may be given another one. X11 does not report when a client has read a
/// key, so this is also how long a client may stall and still see the right
/// character; 250 ms was too short for a briefly busy one.
const SPARE_REUSE_DELAY: Duration = Duration::from_secs(1);
/// Text whose characters would wait longer than this in all for spares is
/// refused before anything is erased.
const MAX_REUSE_WAIT: Duration = Duration::from_secs(60);
/// Text being typed stops past this: spares were lost since it was accepted.
/// The margin covers timing overhead and spares still resting from an earlier
/// text, so accepted text is not stopped for those.
const REUSE_WAIT_STOP: Duration = Duration::from_secs(75);
const SPARE_WAIT_POLL_INTERVAL: Duration = Duration::from_millis(5);
/// Wait for the server after this many keys, so output never runs far
/// ahead of what it has delivered.
const SYNC_EVERY: usize = 8;

const XK_BACKSPACE: u32 = 0xff08;
const XK_LEFT: u32 = 0xff51;
const XK_SHIFT_L: u32 = 0xffe1;
const XK_ISO_LEVEL3_SHIFT: u32 = 0xfe03;

pub type LayoutSource = Box<dyn FnMut() -> Option<X11LayoutSnapshot> + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stroke {
    keycode: u8,
    shift: bool,
    level3: bool,
}

/// Keys and characters of one layout under one Caps Lock state.
struct Layout {
    generation: u64,
    caps_lock: bool,
    chars: HashMap<char, Stroke>,
    shift: u8,
    level3: Option<u8>,
    backspace: u8,
    left: u8,
}

struct Spare {
    keycode: u8,
    original_mapping: Vec<u32>,
    ch: Option<char>,
    assigned_mapping: Option<[u32; 2]>,
    last_used: Option<Instant>,
    /// Typed with since the server last confirmed the output; `last_used`
    /// moves to that confirmation, so a slow server does not use up the
    /// time meant for the client.
    unconfirmed: bool,
    available: bool,
}

pub struct XTestInjector {
    conn: RustConnection,
    root: Window,
    layout_source: LayoutSource,
    layout: Option<Layout>,
    spares: Vec<Spare>,
    pending_xtest: Vec<SequenceNumber>,
    checkpoint: Option<OutputCheckpoint>,
    progress: usize,
    /// Units (one erased grapheme or one typed character) whose XTEST
    /// requests were sent but not yet confirmed, each with the end of its
    /// requests in `pending_xtest`. They count as progress only after a
    /// sync shows every request they made succeeded.
    submitted_units: Vec<(OutputUnit, usize)>,
    unsynced: usize,
    /// Time the current text has waited for spares.
    reuse_waited: Duration,
    /// Caps Lock changed after the character map was planned (seen from
    /// an XKB state event; no round trip per character).
    caps_lock_changed: bool,
}

impl XTestInjector {
    pub fn connect(layout_source: LayoutSource) -> Result<Self, X11Error> {
        let (conn, screen) = connect(None)?;
        let root = conn.setup().roots[screen].root;
        conn.xtest_get_version(2, 2)
            .map_err(|_| X11Error::MissingExtension("XTEST"))?
            .reply()
            .map_err(|_| X11Error::MissingExtension("XTEST"))?;
        let reply = conn
            .xkb_use_extension(1, 0)
            .map_err(|_| X11Error::MissingExtension("XKEYBOARD"))?
            .reply()
            .map_err(|_| X11Error::MissingExtension("XKEYBOARD"))?;
        if !reply.supported {
            return Err(X11Error::MissingExtension("XKEYBOARD"));
        }
        // Caps Lock decides which keystroke types a letter. Its changes are
        // read from these events between characters, so output planned for
        // one Caps Lock state stops when the state changes.
        conn.xkb_select_events(
            xkb::ID::USE_CORE_KBD.into(),
            xkb::EventType::from(0u16),
            xkb::EventType::STATE_NOTIFY,
            xkb::MapPart::from(0u16),
            xkb::MapPart::from(0u16),
            &xkb::SelectEventsAux::default(),
        )?
        .check()?;
        let spares = spare_keycodes(&conn)?;
        Ok(Self {
            conn,
            root,
            layout_source,
            layout: None,
            spares,
            pending_xtest: Vec::new(),
            checkpoint: None,
            progress: 0,
            submitted_units: Vec::new(),
            unsynced: 0,
            reuse_waited: Duration::ZERO,
            caps_lock_changed: false,
        })
    }

    /// Bring the character map up to date with the active layout and the
    /// server's Caps Lock state.
    pub(crate) fn ensure_layout(&mut self) -> Result<(), InjectorError> {
        // Events from before this read describe older states.
        while self.conn.poll_for_event().map_err(protocol)?.is_some() {}
        self.caps_lock_changed = false;
        let snapshot =
            (self.layout_source)().ok_or_else(|| error("the active keyboard layout is unknown"))?;
        let locked = self
            .conn
            .xkb_get_state(xkb::ID::USE_CORE_KBD.into())
            .map_err(protocol)?
            .reply()
            .map_err(protocol)?
            .locked_mods;
        let caps_lock = locked.contains(ModMask::LOCK);
        if self.layout.as_ref().is_some_and(|layout| {
            layout.generation == snapshot.generation && layout.caps_lock == caps_lock
        }) {
            return Ok(());
        }
        let keymap = compile_snapshot(&snapshot)
            .ok_or_else(|| error("could not compile the active keyboard layout"))?;
        let layout = build_layout(&keymap, &snapshot, caps_lock)?;
        self.layout = Some(layout);
        Ok(())
    }

    fn layout(&self) -> &Layout {
        self.layout.as_ref().expect("ensure_layout ran first")
    }

    fn check(&self) -> Result<(), InjectorError> {
        if let Some(checkpoint) = &self.checkpoint {
            checkpoint
                .check()
                .map_err(|message| error(format!("output interrupted: {message}")))?;
        }
        Ok(())
    }

    fn check_generation(&mut self, expected: u64) -> Result<(), InjectorError> {
        self.check()?;
        if self.caps_lock_changed_since_planning()? {
            return Err(error(
                "Caps Lock changed during output; remaining text was stopped",
            ));
        }
        if (self.layout_source)().map(|snapshot| snapshot.generation) != Some(expected) {
            return Err(error(
                "keyboard layout or focus changed during output; remaining text was stopped",
            ));
        }
        Ok(())
    }

    /// Whether a Caps Lock change arrived since the character map was
    /// planned. Reads only events already received.
    fn caps_lock_changed_since_planning(&mut self) -> Result<bool, InjectorError> {
        let Some(planned) = self.layout.as_ref().map(|layout| layout.caps_lock) else {
            return Ok(false);
        };
        while let Some(event) = self.conn.poll_for_event().map_err(protocol)? {
            if let x11rb::protocol::Event::XkbStateNotify(event) = event {
                if event.locked_mods.contains(ModMask::LOCK) != planned {
                    self.caps_lock_changed = true;
                }
            }
        }
        Ok(self.caps_lock_changed)
    }

    fn key(&mut self, keycode: u8, press: bool) -> Result<(), InjectorError> {
        let kind = if press {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        let cookie = self
            .conn
            .xtest_fake_input(kind, keycode, x11rb::CURRENT_TIME, self.root, 0, 0, 0)
            .map_err(protocol)?;
        // Keep the request checked. Dropping a void cookie tells x11rb to
        // discard the request's error into the event queue, where sync()
        // would never see it; forgetting it leaves the error to be
        // collected by check_for_error() with this sequence number.
        self.pending_xtest.push(cookie.sequence_number());
        std::mem::forget(cookie);
        Ok(())
    }

    /// Wait until the server has processed everything sent so far.
    fn sync(&mut self) -> Result<(), InjectorError> {
        self.conn
            .get_input_focus()
            .map_err(protocol)?
            .reply()
            .map_err(protocol)?;
        self.unsynced = 0;
        let confirmed = Instant::now();
        for spare in &mut self.spares {
            if std::mem::take(&mut spare.unconfirmed) {
                spare.last_used = Some(confirmed);
            }
        }
        let mut first_error = None;
        for (index, sequence) in self.pending_xtest.drain(..).enumerate() {
            if let Err(error) = self.conn.check_for_error(sequence) {
                if first_error.is_none() {
                    first_error = Some((index, error));
                }
            }
        }
        // Confirm, in order, the units whose every request came before the
        // first failure. Later units are not reported delivered: progress
        // stays at what the server is known to have accepted.
        let failed_at = first_error.as_ref().map(|(index, _)| *index);
        for (unit, end) in std::mem::take(&mut self.submitted_units) {
            if failed_at.is_some_and(|failed| end > failed) {
                break;
            }
            self.confirm(unit);
        }
        first_error.map_or(Ok(()), |(_, error)| Err(protocol(error)))
    }

    /// Note a unit whose requests were all just sent.
    fn submit(&mut self, unit: OutputUnit) {
        self.submitted_units.push((unit, self.pending_xtest.len()));
    }

    fn confirm(&mut self, unit: OutputUnit) {
        self.progress += 1;
        if let Some(checkpoint) = &self.checkpoint {
            match unit {
                OutputUnit::Erased => checkpoint.record_erasure(1),
                OutputUnit::Inserted => checkpoint.record_insertion(1),
            }
        }
    }

    fn tap(
        &mut self,
        keycode: u8,
        shift: Option<u8>,
        level3: Option<u8>,
    ) -> Result<(), InjectorError> {
        let held: Vec<u8> = [shift, level3].into_iter().flatten().collect();
        let mut result = Ok(());
        for &modifier in &held {
            result = result.and_then(|()| self.key(modifier, true));
        }
        result = result
            .and_then(|()| self.key(keycode, true))
            .and_then(|()| self.key(keycode, false));
        // Release every modifier even after a failure, so none stays down.
        for &modifier in held.iter().rev() {
            let release = self.key(modifier, false);
            result = result.and(release);
        }
        result?;
        self.unsynced += 1;
        Ok(())
    }

    /// Sync once enough taps are outstanding. Called after a tap's unit is
    /// submitted, never inside `tap`, so a unit the server confirms here is
    /// always on record to be counted.
    fn sync_if_due(&mut self) -> Result<(), InjectorError> {
        if self.unsynced >= SYNC_EVERY {
            self.sync()?;
        }
        Ok(())
    }

    /// A spare keycode holding `assigned` (see `spare_mapping`), mapping
    /// one if needed.
    fn spare_for(
        &mut self,
        ch: char,
        assigned: [u32; 2],
        generation: u64,
    ) -> Result<u8, InjectorError> {
        let matching = self
            .spares
            .iter()
            .enumerate()
            .filter(|(_, spare)| spare.available && spare.assigned_mapping == Some(assigned))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        for index in matching {
            let expected = self.spares[index]
                .assigned_mapping
                .expect("a mapped spare has an owned mapping");
            let current =
                current_keysyms(&self.conn, self.spares[index].keycode).map_err(protocol)?;
            if mapping_is_owned(&current, expected) {
                self.spares[index].last_used = Some(Instant::now());
                self.spares[index].unconfirmed = true;
                return Ok(self.spares[index].keycode);
            }
            // A layout manager or another client changed this keycode. Never
            // emit a key against a mapping we no longer own, and never restore
            // over the new owner's mapping.
            self.spares[index].ch = None;
            self.spares[index].assigned_mapping = None;
            self.spares[index].available = false;
        }

        loop {
            // Prefer the spare idle longest (or never used), but revalidate it
            // immediately before changing the server-wide mapping.
            let Some(index) = (0..self.spares.len())
                .filter(|&index| self.spares[index].available)
                .min_by_key(|&index| self.spares[index].last_used)
            else {
                return Err(error(format!(
                    "the active layout cannot type U+{:04X}; all X server spare keycodes are in use",
                    ch as u32
                )));
            };
            if self.spares[index].unconfirmed {
                self.sync()?;
            }
            if let Some(last_used) = self.spares[index].last_used {
                let free_at = last_used + SPARE_REUSE_DELAY;
                let started = Instant::now();
                if free_at > started {
                    // Other clients may have claimed spares since preflight.
                    if self.reuse_waited + (free_at - started) > REUSE_WAIT_STOP {
                        return Err(error(
                            "too few X server keycodes are left to type the remaining text; it was stopped",
                        ));
                    }
                    self.sync()?;
                    loop {
                        let left = free_at.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        self.check_generation(generation)?;
                        std::thread::sleep(left.min(SPARE_WAIT_POLL_INTERVAL));
                    }
                    self.reuse_waited += started.elapsed();
                }
            }

            // Focus/layout can change while waiting for a keycode to become
            // reusable. Recheck before touching the server-wide keymap.
            self.check_generation(generation)?;

            let keycode = self.spares[index].keycode;
            let previous = self.spares[index].assigned_mapping;
            // Check ownership and remap with the server grabbed, so no other
            // client can change this keycode between the check and the
            // change. The grab covers only these few round trips, never
            // typing or the reuse delay.
            let claimed = with_server_grabbed(&self.conn, |conn| {
                let current = current_keysyms(conn, keycode).map_err(protocol)?;
                // A spare WayExpand mapped earlier is reusable while it
                // still holds exactly that mapping; an unmapped one while it
                // is still empty. Anything else belongs to another client.
                let reusable = match previous {
                    Some(previous) => mapping_is_owned(&current, previous),
                    None => mapping_is_unassigned(&current),
                };
                if !reusable {
                    return Ok(false);
                }
                conn.change_keyboard_mapping(1, keycode, 2, &assigned)
                    .map_err(protocol)?
                    .check()
                    .map_err(protocol)?;
                let current = current_keysyms(conn, keycode).map_err(protocol)?;
                Ok(mapping_is_owned(&current, assigned))
            })?;
            if !claimed {
                self.spares[index].ch = None;
                self.spares[index].assigned_mapping = None;
                self.spares[index].available = false;
                continue;
            }
            let spare = &mut self.spares[index];
            spare.ch = Some(ch);
            spare.assigned_mapping = Some(assigned);
            spare.last_used = Some(Instant::now());
            spare.unconfirmed = true;
            return Ok(keycode);
        }
    }

    /// Refresh spare ownership in one X11 round trip. This runs during
    /// preflight so an external mapping change is caught before the trigger
    /// has been erased.
    fn refresh_spare_states(&mut self) -> Result<(), InjectorError> {
        if self.spares.is_empty() {
            return Ok(());
        }
        let setup = self.conn.setup();
        let min_keycode = setup.min_keycode;
        let count = setup.max_keycode - setup.min_keycode + 1;
        let mapping = self
            .conn
            .get_keyboard_mapping(min_keycode, count)
            .map_err(protocol)?
            .reply()
            .map_err(protocol)?;
        let per_keycode = usize::from(mapping.keysyms_per_keycode).max(1);
        for spare in &mut self.spares {
            let offset = usize::from(spare.keycode - min_keycode);
            let start = offset.saturating_mul(per_keycode);
            let Some(current) = mapping.keysyms.get(start..start + per_keycode) else {
                spare.available = false;
                continue;
            };
            if spare
                .assigned_mapping
                .is_some_and(|assigned| mapping_is_owned(current, assigned))
            {
                spare.available = true;
            } else if mapping_is_unassigned(current) {
                spare.ch = None;
                spare.assigned_mapping = None;
                spare.available = true;
            } else {
                // Do not reuse or later restore a keycode another client or
                // layout manager has claimed.
                spare.ch = None;
                spare.assigned_mapping = None;
                spare.available = false;
            }
        }
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<(), InjectorError> {
        self.ensure_layout()?;
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(error("text exceeds the XTest output limit"));
        }
        let generation = self.layout().generation;
        self.reuse_waited = Duration::ZERO;
        for ch in text.chars() {
            self.check_generation(generation)?;
            if ch.is_control() && ch != '\n' && ch != '\t' {
                return Err(error("control characters cannot be typed"));
            }
            let layout = self.layout();
            let (shift, level3) = (layout.shift, layout.level3);
            match layout.chars.get(&ch).copied() {
                Some(stroke) => self.tap(
                    stroke.keycode,
                    stroke.shift.then_some(shift),
                    if stroke.level3 { level3 } else { None },
                )?,
                None => {
                    let (mapping, with_shift) = spare_mapping(ch, layout.caps_lock);
                    let keycode = self.spare_for(ch, mapping, generation)?;
                    self.check_generation(generation)?;
                    self.tap(keycode, with_shift.then_some(shift), None)?;
                }
            }
            self.submit(OutputUnit::Inserted);
            self.sync_if_due()?;
        }
        self.sync()
    }

    fn erase_graphemes(&mut self, trigger: &str) -> Result<(), InjectorError> {
        self.ensure_layout()?;
        let backspace = self.layout().backspace;
        let count = unicode_segmentation::UnicodeSegmentation::graphemes(trigger, true).count();
        for _ in 0..count {
            self.check()?;
            self.tap(backspace, None, None)?;
            self.submit(OutputUnit::Erased);
            self.sync_if_due()?;
        }
        self.sync()
    }

    /// After output stopped early, learn from the server which of the
    /// units already sent were accepted, so progress is neither lost nor
    /// overstated; the original error is kept.
    fn confirm_after_failure(
        &mut self,
        result: Result<(), InjectorError>,
    ) -> Result<(), InjectorError> {
        if result.is_err() && !self.submitted_units.is_empty() {
            let _ = self.sync();
        }
        result
    }

    fn clear_spares(&mut self) {
        if let Err(error) = self.sync() {
            tracing::warn!(%error, "X11 output had an unchecked request error during shutdown");
        }
        // Give slow X clients the same grace period used before reassigning
        // a spare, so they can resolve the key event using its assigned map.
        if let Some(restore_after) = self
            .spares
            .iter()
            .filter(|spare| spare.assigned_mapping.is_some())
            .filter_map(|spare| spare.last_used)
            .map(|last_used| last_used + SPARE_REUSE_DELAY)
            .max()
        {
            let now = Instant::now();
            if restore_after > now {
                std::thread::sleep(restore_after - now);
            }
        }
        for spare in &mut self.spares {
            let Some(assigned) = spare.assigned_mapping else {
                continue;
            };
            let per_keycode = match u8::try_from(spare.original_mapping.len()) {
                Ok(per_keycode) => per_keycode,
                Err(error) => {
                    tracing::warn!(keycode = spare.keycode, %error, "cannot restore X11 key mapping: original row is too wide");
                    continue;
                }
            };
            let keycode = spare.keycode;
            let original = &spare.original_mapping;
            // Restore only a mapping WayExpand still owns, checked and
            // changed under one short server grab.
            let restored = with_server_grabbed(&self.conn, |conn| {
                let current = current_keysyms(conn, keycode).map_err(protocol)?;
                if !mapping_is_owned(&current, assigned) {
                    return Ok(false);
                }
                conn.change_keyboard_mapping(1, keycode, per_keycode, original)
                    .map_err(protocol)?
                    .check()
                    .map_err(protocol)?;
                Ok(true)
            });
            match restored {
                Ok(true) => {
                    spare.ch = None;
                    spare.assigned_mapping = None;
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(keycode, %error, "could not restore original X11 key mapping");
                }
            }
        }
        if let Ok(cookie) = self.conn.get_input_focus() {
            if let Err(error) = cookie.reply() {
                tracing::warn!(%error, "X11 did not acknowledge key mapping cleanup");
            }
        }
    }
}

impl Drop for XTestInjector {
    fn drop(&mut self) {
        self.clear_spares();
    }
}

/// Run `operation` with the X server grabbed, so requests from other clients
/// wait until it finishes. The grab is released on every path, including
/// errors.
fn with_server_grabbed<T>(
    conn: &RustConnection,
    operation: impl FnOnce(&RustConnection) -> Result<T, InjectorError>,
) -> Result<T, InjectorError> {
    conn.grab_server()
        .map_err(protocol)?
        .check()
        .map_err(protocol)?;
    let result = operation(conn);
    let released = conn
        .ungrab_server()
        .map_err(protocol)
        .and_then(|cookie| cookie.check().map_err(protocol));
    match (result, released) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
    }
}

/// How long typing characters that need `mappings`, in order, waits for
/// spares to become reusable, with `spares` of them.
fn reuse_wait(mappings: &[[u32; 2]], spares: usize) -> Duration {
    // Each spare in use: its mapping and when it was last typed, oldest
    // first. Time passes only by waiting.
    let mut in_use: Vec<([u32; 2], Duration)> = Vec::with_capacity(spares);
    let mut now = Duration::ZERO;
    for mapping in mappings {
        if let Some(index) = in_use.iter().position(|(used, _)| used == mapping) {
            in_use.remove(index);
        } else if in_use.len() >= spares {
            if in_use.is_empty() {
                return Duration::MAX;
            }
            let (_, last_used) = in_use.remove(0);
            now = now.max(last_used + SPARE_REUSE_DELAY);
        }
        in_use.push((*mapping, now));
    }
    now
}

/// Keycodes with no symbol in the server's mapping.
fn spare_keycodes(conn: &RustConnection) -> Result<Vec<Spare>, X11Error> {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let mapping = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
    let per = usize::from(mapping.keysyms_per_keycode).max(1);
    Ok(mapping
        .keysyms
        .chunks(per)
        .zip(min..=max)
        .filter(|(syms, _)| mapping_is_unassigned(syms))
        .map(|(syms, keycode)| Spare {
            keycode,
            original_mapping: syms.to_vec(),
            ch: None,
            assigned_mapping: None,
            last_used: None,
            unconfirmed: false,
            available: true,
        })
        // Keep a few for other tools (xdotool picks the same way).
        .take(8)
        .collect())
}

fn current_keysyms(conn: &RustConnection, keycode: u8) -> Result<Vec<u32>, X11Error> {
    let mapping = conn.get_keyboard_mapping(keycode, 1)?.reply()?;
    let per_keycode = usize::from(mapping.keysyms_per_keycode).max(1);
    Ok(mapping.keysyms.into_iter().take(per_keycode).collect())
}

fn mapping_is_unassigned(mapping: &[u32]) -> bool {
    !mapping.is_empty() && mapping.iter().all(|&keysym| keysym == 0)
}

/// XChangeKeyboardMapping may pad a row to the server's current mapping
/// width, and an XKB server reports a one-group key's symbols again in the
/// core row's second-group columns (the X server shows `[é, é]` as
/// `[é, é, é, é, 0, 0, 0]`). Only the two symbols WayExpand assigned, that
/// copy, and zero padding establish ownership; any other symbol means
/// another client changed the row.
fn mapping_is_owned(current: &[u32], assigned: [u32; 2]) -> bool {
    let width = assigned.len();
    if current.len() < width || current[..width] != assigned {
        return false;
    }
    let rest = &current[width..];
    let rest = match rest.get(..width) {
        Some(copy) if copy == assigned => &rest[width..],
        _ => rest,
    };
    rest.iter().all(|&keysym| keysym == 0)
}

fn keysym_for(ch: char) -> u32 {
    xkeysym::Keysym::from_char(ch).raw()
}

/// The two symbols a spare keycode gets for `ch`, and whether Shift is held
/// when it is typed. `[ch, ch]` normally. Under Caps Lock a lowercase letter
/// with a one-character upper case would come out upper case, because that
/// key type does not consume Lock; `[ch, upper]` gives the key an alphabetic
/// type instead, where Shift with Caps Lock selects `ch`.
fn spare_mapping(ch: char, caps_lock: bool) -> ([u32; 2], bool) {
    let keysym = keysym_for(ch);
    if caps_lock && ch.is_lowercase() {
        let mut upper = ch.to_uppercase();
        if let (Some(upper), None) = (upper.next(), upper.next()) {
            if upper != ch {
                return ([keysym, keysym_for(upper)], true);
            }
        }
    }
    ([keysym, keysym], false)
}

fn build_layout(
    keymap: &Keymap,
    snapshot: &X11LayoutSnapshot,
    caps_lock: bool,
) -> Result<Layout, InjectorError> {
    let group = snapshot.group as usize;
    if group >= keymap.num_layouts() {
        return Err(error("the active XKB group is out of range"));
    }
    let shift = keycode_of(keymap, group, XK_SHIFT_L)
        .ok_or_else(|| error("the active layout has no Shift key"))?;
    let backspace = keycode_of(keymap, group, XK_BACKSPACE)
        .ok_or_else(|| error("the active layout has no BackSpace key"))?;
    let left = keycode_of(keymap, group, XK_LEFT)
        .ok_or_else(|| error("the active layout has no Left key"))?;
    let level3 = keycode_of(keymap, group, XK_ISO_LEVEL3_SHIFT);
    // X's Lock is real modifier 1, the same bit in xkbcommon's mask.
    let locked = if caps_lock { 1 << 1 } else { 0 };
    let mut chars = HashMap::new();
    for (with_shift, with_level3) in [(false, false), (true, false), (false, true), (true, true)] {
        if with_level3 && level3.is_none() {
            continue;
        }
        let mut state = State::new(keymap.clone());
        state.update_mask(0, 0, locked, 0, 0, group);
        if with_shift {
            state.update_key(u32::from(shift), KeyDirection::Down);
        }
        if let (true, Some(level3)) = (with_level3, level3) {
            state.update_key(u32::from(level3), KeyDirection::Down);
        }
        for &keycode in keymap.iter_keycodes() {
            if keycode > 255 {
                continue;
            }
            // The server would type another character with this keystroke
            // under Caps Lock; such characters go through a spare keycode.
            if caps_lock
                && snapshot.caps_lock_mismatches.contains(&CapsLockMismatch {
                    keycode: keycode as u8,
                    shift: with_shift,
                    level3: with_level3,
                })
            {
                continue;
            }
            // One symbol, after the Caps Lock transformation clients apply:
            // where a key's type does not consume Lock (French `é 2`),
            // Caps Lock upper-cases a lowercase symbol, so that key types
            // `É`, not `é`. A key with several symbols on a level types
            // several characters and is not used for any of them.
            {
                let Some(ch) = state
                    .key_get_one_sym(keycode)
                    .and_then(|sym| sym.key_char())
                else {
                    continue;
                };
                // Return and Tab produce '\r' and '\t'; a newline is typed
                // with Return.
                let ch = if ch == '\r' { '\n' } else { ch };
                chars.entry(ch).or_insert(Stroke {
                    keycode: keycode as u8,
                    shift: with_shift,
                    level3: with_level3,
                });
            }
        }
    }
    Ok(Layout {
        generation: snapshot.generation,
        caps_lock,
        chars,
        shift,
        level3,
        backspace,
        left,
    })
}

fn error(message: impl Into<String>) -> InjectorError {
    InjectorError {
        backend: BACKEND_NAME,
        message: message.into(),
        retryable: false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputUnit {
    Erased,
    Inserted,
}

fn protocol(error: impl std::fmt::Display) -> InjectorError {
    InjectorError {
        backend: BACKEND_NAME,
        message: format!("X server: {error}"),
        retryable: false,
    }
}

impl TextInjector for XTestInjector {
    fn name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn capabilities(&self) -> InjectorCapabilities {
        InjectorCapabilities {
            insertion_mode: "layout-aware-xtest-key-events",
            max_text_chars: MAX_TEXT_CHARS,
            atomic_replace: false,
            // Backspaces are sent without seeing the target's text.
            replacement_guarantee: wayexpand_core::ReplacementGuarantee::BestEffort,
            // A character not on the layout is typed through a spare keycode.
            full_unicode: !self.spares.is_empty(),
            layout_checked_text: true,
            cursor_reposition: true,
            // Every character and every poll while waiting for a spare runs
            // the checkpoint; MAX_REUSE_WAIT bounds the whole.
            checkpoints_show_progress: true,
            ..Default::default()
        }
    }

    fn uses_paced_synthetic_output(&self) -> bool {
        true
    }

    fn replace_error_may_have_applied(&self) -> bool {
        true
    }

    fn preflight_text(&mut self, text: &str) -> Result<(), InjectorError> {
        self.ensure_layout()?;
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(error("text exceeds the XTest output limit"));
        }
        if text
            .chars()
            .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
        {
            return Err(error("text contains a control character"));
        }
        let layout = self.layout();
        let unsupported: Vec<[u32; 2]> = text
            .chars()
            .filter(|ch| !layout.chars.contains_key(ch))
            .map(|ch| spare_mapping(ch, layout.caps_lock).0)
            .collect();
        let has_unsupported = !unsupported.is_empty();
        if has_unsupported {
            self.refresh_spare_states()?;
        }
        // One usable spare is enough for any number of distinct characters:
        // spare_for() remaps a spare WayExpand owns once its reuse delay
        // has passed.
        if !self.spares.iter().any(|spare| spare.available) && has_unsupported {
            return Err(error(
                "text contains a character unavailable on the active layout and no unclaimed X server keycode is available",
            ));
        }
        let available = self.spares.iter().filter(|spare| spare.available).count();
        if has_unsupported && reuse_wait(&unsupported, available) > MAX_REUSE_WAIT {
            return Err(error(format!(
                "text has too many characters unavailable on the active layout for the {available} unclaimed X server keycodes",
            )));
        }
        Ok(())
    }

    fn set_output_checkpoint(&mut self, checkpoint: OutputCheckpoint) {
        self.checkpoint = Some(checkpoint);
    }

    fn reset_output_progress(&mut self) {
        self.progress = 0;
        self.submitted_units.clear();
    }

    fn output_progress(&self) -> wayexpand_core::OutputProgress {
        self.checkpoint.as_ref().map_or_else(
            wayexpand_core::OutputProgress::default,
            OutputCheckpoint::progress,
        )
    }

    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        let result = self.erase_graphemes(trigger);
        self.confirm_after_failure(result)
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        let result = self.type_text(text);
        self.confirm_after_failure(result)
    }

    /// One tap of a key by Linux evdev code (X keycodes are evdev + 8).
    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError> {
        let keycode = u8::try_from(keycode + 8).map_err(|_| error("the key has no X keycode"))?;
        self.tap(keycode, None, None)?;
        self.sync()
    }

    fn move_cursor_left(&mut self, count: usize) -> Result<(), InjectorError> {
        self.ensure_layout()?;
        let left = self.layout().left;
        for _ in 0..count {
            self.tap(left, None, None)?;
            self.sync_if_due()?;
        }
        self.sync()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn us() -> Option<(Keymap, X11LayoutSnapshot)> {
        let snapshot = X11LayoutSnapshot {
            generation: 1,
            group: 0,
            rules: Some("evdev".into()),
            model: Some("pc105".into()),
            layout: Some("us".into()),
            variant: Some(String::new()),
            options: None,
            caps_lock_mismatches: Vec::new(),
        };
        Some((compile_snapshot(&snapshot)?, snapshot))
    }

    /// A keystroke the server resolves differently under Caps Lock (French
    /// AltGr+s, WX-1226B-02) is never planned while Caps Lock is on, so its
    /// characters go through a spare keycode; without Caps Lock it is used.
    /// French `<AE02>` is `é 2`: its key type does not consume Lock, so
    /// under Caps Lock clients upper-case its first level to `É`. That key
    /// must not be planned for `é` then.
    #[test]
    fn caps_lock_upper_cases_symbols_on_keys_that_do_not_consume_it() {
        let snapshot = X11LayoutSnapshot {
            generation: 1,
            layout: Some("fr".into()),
            variant: Some(String::new()),
            rules: Some("evdev".into()),
            model: Some("pc105".into()),
            ..X11LayoutSnapshot::default()
        };
        let Some(keymap) = compile_snapshot(&snapshot) else {
            return;
        };
        let unlocked = build_layout(&keymap, &snapshot, false).unwrap();
        assert_eq!(unlocked.chars[&'é'].keycode, 11);
        let locked = build_layout(&keymap, &snapshot, true).unwrap();
        assert!(
            locked
                .chars
                .get(&'é')
                .is_none_or(|stroke| stroke.keycode != 11),
            "under Caps Lock <AE02> types É, not é"
        );
        let upper = locked.chars[&'É'];
        assert_eq!(
            (upper.keycode, upper.shift, upper.level3),
            (11, false, false)
        );
        // Letters keep the inverted Shift level.
        assert!(locked.chars[&'a'].shift);
    }

    #[test]
    fn spares_type_lowercase_letters_exactly_under_caps_lock() {
        let sym = keysym_for;
        assert_eq!(spare_mapping('é', false), ([sym('é'), sym('é')], false));
        assert_eq!(spare_mapping('é', true), ([sym('é'), sym('É')], true));
        assert_eq!(spare_mapping('É', true), ([sym('É'), sym('É')], false));
        assert_eq!(spare_mapping('漢', true), ([sym('漢'), sym('漢')], false));
        // "ß".to_uppercase() is "SS": no one-character pair to use.
        assert_eq!(spare_mapping('ß', true), ([sym('ß'), sym('ß')], false));
    }

    #[test]
    fn caps_lock_mismatches_are_not_planned_under_caps_lock() {
        let mut snapshot = X11LayoutSnapshot {
            generation: 1,
            layout: Some("fr".into()),
            variant: Some(String::new()),
            rules: Some("evdev".into()),
            model: Some("pc105".into()),
            ..X11LayoutSnapshot::default()
        };
        let Some(keymap) = compile_snapshot(&snapshot) else {
            return;
        };
        snapshot.caps_lock_mismatches = vec![CapsLockMismatch {
            keycode: 39,
            shift: false,
            level3: true,
        }];
        let unlocked = build_layout(&keymap, &snapshot, false).unwrap();
        let sharp_s = unlocked.chars[&'ß'];
        assert_eq!(
            (sharp_s.keycode, sharp_s.shift, sharp_s.level3),
            (39, false, true)
        );
        let locked = build_layout(&keymap, &snapshot, true).unwrap();
        assert!(
            locked
                .chars
                .values()
                .all(|stroke| !(stroke.keycode == 39 && !stroke.shift && stroke.level3)),
            "the mismatched keystroke is not used under Caps Lock"
        );
        // Letters on the same key keep their own keystrokes.
        assert_eq!(locked.chars[&'s'].keycode, 39);
    }

    #[test]
    fn layout_characters_use_their_own_keys() {
        let Some((keymap, snapshot)) = us() else {
            return; // no XKB data on this machine
        };
        let layout = build_layout(&keymap, &snapshot, false).unwrap();
        assert_eq!(layout.shift, 50);
        assert_eq!(layout.backspace, 22);
        assert_eq!(layout.left, 113);
        let a = layout.chars[&'a'];
        assert_eq!((a.keycode, a.shift), (38, false));
        let upper = layout.chars[&'A'];
        assert_eq!((upper.keycode, upper.shift), (38, true));
        assert_eq!(layout.chars[&'\n'].keycode, 36);
        assert!(!layout.chars.contains_key(&'é'), "typed through a spare");
    }

    #[test]
    fn caps_lock_inverts_the_shift_level_of_letters() {
        let Some((keymap, snapshot)) = us() else {
            return;
        };
        let layout = build_layout(&keymap, &snapshot, true).unwrap();
        assert!(layout.chars[&'a'].shift);
        assert!(!layout.chars[&'A'].shift);
        assert!(!layout.chars[&'1'].shift, "Caps Lock leaves digits alone");
    }

    #[test]
    fn keysyms_for_characters() {
        assert_eq!(keysym_for('a'), 0x61);
        assert_eq!(keysym_for('é'), 0xe9);
        assert_eq!(keysym_for('東'), 0x0100_6771);
    }

    #[test]
    fn reuse_waits_are_counted_per_exhausted_set_of_spares() {
        let distinct: Vec<[u32; 2]> = (0..60).map(|index| [index, index]).collect();
        let seconds = |mappings: &[[u32; 2]], spares| {
            reuse_wait(mappings, spares).as_secs() / SPARE_REUSE_DELAY.as_secs()
        };
        assert_eq!(seconds(&distinct[..8], 8), 0);
        assert_eq!(seconds(&distinct[..9], 8), 1);
        assert_eq!(seconds(&distinct, 8), 7);
        assert_eq!(seconds(&distinct, 1), 59);
        // A character still on its spare needs no wait.
        assert_eq!(seconds(&[distinct[0]; 60], 1), 0);
        let alternating: Vec<_> = (0..60).map(|index| distinct[index % 8]).collect();
        assert_eq!(seconds(&alternating, 8), 0);
        assert_eq!(seconds(&[], 0), 0);
        assert_eq!(reuse_wait(&distinct, 0), Duration::MAX);
    }

    #[test]
    fn spare_mapping_must_still_be_empty_before_assignment() {
        assert!(mapping_is_unassigned(&[0, 0]));
        assert!(mapping_is_unassigned(&[0, 0, 0, 0]));
        assert!(!mapping_is_unassigned(&[]));
        assert!(!mapping_is_unassigned(&[0, 0x61]));
    }

    #[test]
    fn cleanup_only_recognizes_the_mapping_wayexpand_assigned() {
        let assigned = [0xe9, 0xe9];
        assert!(mapping_is_owned(&assigned, assigned));
        assert!(mapping_is_owned(&[0xe9, 0xe9, 0, 0], assigned));
        // What an XKB server reports for the assigned one-group row.
        assert!(mapping_is_owned(
            &[0xe9, 0xe9, 0xe9, 0xe9, 0, 0, 0],
            assigned
        ));
        assert!(!mapping_is_owned(
            &[0xe9, 0xe9, 0xe9, 0x61, 0, 0, 0],
            assigned
        ));
        assert!(!mapping_is_owned(
            &[0xe9, 0xe9, 0xe9, 0xe9, 0x62, 0, 0],
            assigned
        ));
        assert!(!mapping_is_owned(&[0x61, 0x61], assigned));
        assert!(!mapping_is_owned(&[0xe9, 0x61], assigned));
        assert!(!mapping_is_owned(&[0xe9, 0xe9, 0x62], assigned));
    }

    // The tests below need an X server: `scripts/test-x11-e2e.sh` runs them
    // against its private Xvfb (`cargo test -p wayexpand-backend-x11 --lib
    // -- --ignored xvfb_` with DISPLAY naming a disposable server).

    fn xvfb_injector() -> XTestInjector {
        let snapshot = crate::layout::probe_snapshot().expect("X server layout");
        let mut injector = XTestInjector::connect(Box::new(move || Some(snapshot.clone())))
            .expect("XTEST connection");
        injector.ensure_layout().expect("layout");
        injector
    }

    /// Distinct CJK characters no Latin layout types directly.
    fn unsupported(count: usize) -> String {
        "漢字日本語中文韓国東京都庁舎台北上海"
            .chars()
            .take(count)
            .collect()
    }

    /// Output planned without Caps Lock stops at the next character once
    /// Caps Lock is locked, instead of typing letters at the wrong level.
    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_a_caps_lock_change_stops_planned_output() {
        let (other, _) = crate::connect(None).unwrap();
        other.xkb_use_extension(1, 0).unwrap().reply().unwrap();
        let lock = |locked| {
            other
                .xkb_latch_lock_state(
                    xkb::ID::USE_CORE_KBD.into(),
                    ModMask::LOCK,
                    locked,
                    false,
                    xkb::Group::M1,
                    ModMask::default(),
                    false,
                    0,
                )
                .unwrap()
                .check()
                .unwrap();
        };
        // Start unlocked whatever an earlier check left behind.
        lock(ModMask::default());
        let mut injector = xvfb_injector();
        let generation = injector.layout().generation;
        assert!(!injector.layout().caps_lock);
        injector.check_generation(generation).unwrap();
        lock(ModMask::LOCK);
        // The state event reaches the injector's connection; wait for it.
        let deadline = Instant::now() + Duration::from_secs(2);
        let stopped = loop {
            match injector.check_generation(generation) {
                Err(error) => break error,
                Ok(()) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Ok(()) => panic!("a Caps Lock change did not stop output"),
            }
        };
        assert!(stopped.message.contains("Caps Lock"), "{}", stopped.message);
        lock(ModMask::default());
        // Planning again (the next expansion) reads the current state.
        injector.layout = None;
        injector.ensure_layout().unwrap();
        injector.check_generation(generation).unwrap();
    }

    /// Lock or unlock Caps Lock as another client would, returning once
    /// the server has applied it.
    fn set_caps_lock(other: &RustConnection, locked: bool) {
        other
            .xkb_latch_lock_state(
                xkb::ID::USE_CORE_KBD.into(),
                ModMask::LOCK,
                if locked {
                    ModMask::LOCK
                } else {
                    ModMask::default()
                },
                false,
                xkb::Group::M1,
                ModMask::default(),
                false,
                0,
            )
            .unwrap()
            .check()
            .unwrap();
    }

    fn other_client() -> Arc<RustConnection> {
        let (other, _) = crate::connect(None).unwrap();
        other.xkb_use_extension(1, 0).unwrap().reply().unwrap();
        Arc::new(other)
    }

    /// A checkpoint that sets Caps Lock to `locked` at its `at`-th check
    /// (1-based), then gives the state event time to reach the injector's
    /// connection, as a user's key press between two characters would.
    fn caps_lock_checkpoint(
        other: &Arc<RustConnection>,
        at: usize,
        locked: bool,
    ) -> OutputCheckpoint {
        let other = Arc::clone(other);
        let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        OutputCheckpoint::new(move || {
            if checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == at {
                set_caps_lock(&other, locked);
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(())
        })
    }

    /// Keys the server reports as held down.
    fn held_keys(conn: &RustConnection) -> Vec<u8> {
        let keys = conn.query_keymap().unwrap().reply().unwrap().keys;
        (0u16..256)
            .filter(|&keycode| keys[usize::from(keycode / 8)] & (1 << (keycode % 8)) != 0)
            .map(|keycode| keycode as u8)
            .collect()
    }

    /// WX-1226G-01 (second audit): Caps Lock locked between characters of
    /// output that uses Shift. Output stops before the next character,
    /// exactly the characters already accepted are reported, and no key or
    /// modifier is left held.
    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_caps_lock_locked_mid_output_stops_with_exact_progress() {
        let other = other_client();
        set_caps_lock(&other, false);
        let mut injector = xvfb_injector();
        // The third check runs before the third character.
        injector.set_output_checkpoint(caps_lock_checkpoint(&other, 3, true));
        let result = injector.insert("aBcDeF");
        let error = result.expect_err("output continued after Caps Lock changed");
        assert!(error.message.contains("Caps Lock"), "{}", error.message);
        let progress = injector.output_progress();
        assert!(progress.tracked);
        assert_eq!(
            (progress.erased_units, progress.inserted_units),
            (0, 2),
            "only `aB` was sent"
        );
        assert_eq!(
            held_keys(&injector.conn),
            Vec::<u8>::new(),
            "a key stayed down"
        );
        set_caps_lock(&other, false);
    }

    /// Caps Lock locked after a spare keycode was mapped for a character
    /// but before it was typed: nothing is typed, and the spare's original
    /// mapping is restored when the injector closes.
    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_caps_lock_locked_during_spare_remapping_types_nothing() {
        let other = other_client();
        set_caps_lock(&other, false);
        let mut injector = xvfb_injector();
        // Check 1 runs before the character, check 2 before its spare is
        // mapped, check 3 after it is mapped and before it is typed.
        injector.set_output_checkpoint(caps_lock_checkpoint(&other, 3, true));
        let error = injector
            .insert(&unsupported(1))
            .expect_err("output continued after Caps Lock changed");
        assert!(error.message.contains("Caps Lock"), "{}", error.message);
        assert_eq!(injector.output_progress().inserted_units, 0);
        assert_eq!(held_keys(&injector.conn), Vec::<u8>::new());
        let mapped: Vec<u8> = injector
            .spares
            .iter()
            .filter(|spare| spare.assigned_mapping.is_some())
            .map(|spare| spare.keycode)
            .collect();
        assert_eq!(mapped.len(), 1, "the spare was mapped before the change");
        drop(injector);
        for keycode in mapped {
            assert!(
                mapping_is_unassigned(&current_keysyms(&other, keycode).unwrap()),
                "spare keycode {keycode} was not restored"
            );
        }
        set_caps_lock(&other, false);
    }

    /// Caps Lock released mid-output stops it the same way.
    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_caps_lock_unlocked_mid_output_stops_with_exact_progress() {
        let other = other_client();
        set_caps_lock(&other, true);
        let mut injector = xvfb_injector();
        assert!(injector.layout().caps_lock);
        injector.set_output_checkpoint(caps_lock_checkpoint(&other, 4, false));
        let error = injector
            .insert("AbCdEf")
            .expect_err("output continued after Caps Lock changed");
        assert!(error.message.contains("Caps Lock"), "{}", error.message);
        assert_eq!(injector.output_progress().inserted_units, 3);
        assert_eq!(held_keys(&injector.conn), Vec::<u8>::new());
        set_caps_lock(&other, false);
    }

    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_owned_spares_are_remapped_for_more_characters_than_spares() {
        let mut injector = xvfb_injector();
        let spares = injector.spares.len();
        assert!((1..=8).contains(&spares), "{spares} spare keycodes");
        let text = unsupported(spares + 1);
        injector.preflight_text(&text).unwrap();
        injector.insert(&text).unwrap();
        // A second text after the first, as consecutive expansions do.
        let more = unsupported(spares + 3);
        injector.preflight_text(&more).unwrap();
        injector.insert(&more).unwrap();
        assert!(injector.spares.iter().all(|spare| spare.available));
    }

    /// Text that would wait too long for its spares is refused before any
    /// output, and a text already started stops with exact progress.
    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_text_needing_too_many_reuse_waits_is_refused() {
        let mut injector = xvfb_injector();
        injector.spares.truncate(1);
        let seconds = MAX_REUSE_WAIT.as_secs() as u32;
        let long: String = (0..seconds + 2)
            .map(|index| char::from_u32(0x4e00 + index).unwrap())
            .collect();
        let error = injector.preflight_text(&long).unwrap_err();
        assert!(error.message.contains("too many characters"), "{error}");
        injector
            .preflight_text(&long.chars().take(seconds as usize).collect::<String>())
            .unwrap();
        // Repeats need no wait, however many.
        injector.preflight_text(&"漢".repeat(200)).unwrap();
        // The budget is spent, as after losing spares partway.
        injector.insert(&unsupported(1)).unwrap();
        injector.reset_output_progress();
        injector.reuse_waited = REUSE_WAIT_STOP;
        let generation = injector.layout().generation;
        let (mapping, _) = spare_mapping('字', false);
        let error = injector.spare_for('字', mapping, generation).unwrap_err();
        assert!(error.message.contains("too few"), "{error}");
    }

    /// The reuse delay counts from the server's confirmation of the key.
    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_the_reuse_delay_starts_once_the_server_has_the_key() {
        let mut injector = xvfb_injector();
        let generation = injector.layout().generation;
        let (mapping, _) = spare_mapping('漢', false);
        injector.spare_for('漢', mapping, generation).unwrap();
        let assigned = injector.spares[0].last_used.unwrap();
        assert!(injector.spares[0].unconfirmed);
        std::thread::sleep(Duration::from_millis(50));
        injector.sync().unwrap();
        assert!(!injector.spares[0].unconfirmed);
        let confirmed = injector.spares[0].last_used.unwrap();
        assert!(confirmed >= assigned + Duration::from_millis(50));
        // Later confirmations leave it alone.
        injector.sync().unwrap();
        assert_eq!(injector.spares[0].last_used, Some(confirmed));
    }

    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_a_spare_claimed_by_another_client_is_never_remapped_or_restored() {
        let mut injector = xvfb_injector();
        assert!(injector.spares.len() >= 2, "needs two spare keycodes");
        injector.insert(&unsupported(1)).unwrap();
        let claimed = injector
            .spares
            .iter()
            .find(|spare| spare.assigned_mapping.is_some())
            .map(|spare| spare.keycode)
            .unwrap();
        let (other, _) = crate::connect(None).unwrap();
        let foreign = [0x71, 0x71];
        other
            .change_keyboard_mapping(1, claimed, 2, &foreign)
            .unwrap()
            .check()
            .unwrap();
        std::thread::sleep(SPARE_REUSE_DELAY * 2);
        // Enough characters to cycle every spare at least once.
        let text = unsupported(injector.spares.len() + 2);
        injector.preflight_text(&text).unwrap();
        injector.insert(&text).unwrap();
        let spare = injector
            .spares
            .iter()
            .find(|spare| spare.keycode == claimed)
            .unwrap();
        assert!(!spare.available);
        assert_eq!(spare.assigned_mapping, None);
        drop(injector);
        let current = current_keysyms(&other, claimed).unwrap();
        assert!(mapping_is_owned(&current, foreign), "{current:x?}");
        // Leave the disposable server as found for the other tests.
        other
            .change_keyboard_mapping(1, claimed, 2, &[0, 0])
            .unwrap()
            .check()
            .unwrap();
    }

    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_progress_counts_only_units_confirmed_before_a_failed_request() {
        let mut injector = xvfb_injector();
        let checkpoint = OutputCheckpoint::default();
        injector.set_output_checkpoint(checkpoint.clone());
        let a = injector.layout().chars[&'a'];
        // One unit delivered, then a request the server rejects, then a
        // unit sent after it: only the first may be reported.
        injector.tap(a.keycode, None, None).unwrap();
        injector.submit(OutputUnit::Inserted);
        injector.key(0, true).unwrap();
        injector.tap(a.keycode, None, None).unwrap();
        injector.submit(OutputUnit::Inserted);
        assert_eq!(
            checkpoint.progress().inserted_units,
            0,
            "nothing before a sync"
        );
        assert!(injector.sync().is_err());
        assert_eq!(checkpoint.progress().inserted_units, 1);
        // A clean batch confirms everything it sent.
        injector.insert("aa").unwrap();
        assert_eq!(checkpoint.progress().inserted_units, 3);
    }

    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_progress_is_exact_around_the_batch_sync_boundary() {
        // A rejected request just before, at, and just after the automatic
        // sync: every unit confirmed before it is counted, none after it.
        for failed_after in [SYNC_EVERY - 1, SYNC_EVERY, SYNC_EVERY + 1] {
            let mut injector = xvfb_injector();
            let checkpoint = OutputCheckpoint::default();
            injector.set_output_checkpoint(checkpoint.clone());
            let a = injector.layout().chars[&'a'];
            let mut result = Ok(());
            for unit in 0..SYNC_EVERY + 3 {
                if unit == failed_after {
                    injector.key(0, true).unwrap();
                }
                result = injector
                    .tap(a.keycode, None, None)
                    .map(|()| injector.submit(OutputUnit::Inserted))
                    .and_then(|()| injector.sync_if_due());
                if result.is_err() {
                    break;
                }
            }
            if result.is_ok() {
                result = injector.sync();
            }
            assert!(result.is_err(), "failure after {failed_after} units");
            assert_eq!(
                checkpoint.progress().inserted_units,
                failed_after,
                "failure after {failed_after} units"
            );
        }
    }

    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_a_rejected_xtest_request_fails_the_sync() {
        let mut injector = xvfb_injector();
        // Keycode 0 is below every server's minimum: XTEST answers BadValue.
        injector.key(0, true).unwrap();
        assert!(injector.sync().is_err());
        // The error was attributed and consumed; later output is clean.
        injector.sync().unwrap();
    }
}
