//! Output backend for compositors exposing `zwp_virtual_keyboard_v1`.
//!
//! This is deliberately an output-only backend. It does not capture input;
//! pair it with a permitted input source such as the RemoteDesktop/libei
//! backend when building a complete daemon.

use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    os::fd::{AsFd, BorrowedFd},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use thiserror::Error;
use unicode_segmentation::UnicodeSegmentation;
use wayexpand_core::{
    select_wayland_seat, InjectorCapabilities, InjectorError, KeyEventState, Modifiers,
    OutputCheckpoint, TextInjector, WaylandSeatCandidate, WaylandSeatSelectionError,
};
use wayland_client::{
    protocol::{wl_callback, wl_keyboard, wl_registry, wl_seat::WlSeat},
    Connection, Dispatch, EventQueue, QueueHandle,
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

const BACKEND_NAME: &str = "wlroots-virtual-keyboard";
const BACKSPACE_EVDEV_KEYCODE: u32 = 14;
const BACKSPACE_INPUT_XKB_KEYCODE: u32 = BACKSPACE_EVDEV_KEYCODE + 8;
// Keycodes below are XKB keycodes, as written in the generated keymap. The
// protocol's `key` request carries Linux evdev codes, which every client
// turns back into XKB keycodes by adding 8; `wire_keycode` does the reverse.
const XKB_EVDEV_OFFSET: u32 = 8;
// XKB keycode 8 would go out as evdev 0 (KEY_RESERVED), so the fixed keys
// start at 9.
const BACKSPACE_KEYCODE: u32 = 9;
// Reserved alongside BackSpace in every generated keymap, for `{{cursor}}`
// placement after a replacement has already been typed.
const LEFT_KEYCODE: u32 = 10;
const FIRST_DYNAMIC_KEYCODE: u32 = BACKSPACE_INPUT_XKB_KEYCODE + 1;
const KEYCODE_LIMIT: u32 = 255;
/// K9/K10 are reserved for erase/cursor control, leaving 11..254 for output.
const MAX_UNIQUE_OUTPUT_CHARS: usize = (KEYCODE_LIMIT - FIRST_DYNAMIC_KEYCODE) as usize;
const MAX_OUTPUT_CHARS: usize = 8192;
const INITIAL_ROUNDTRIP_TIMEOUT: Duration = Duration::from_secs(5);
static KEYMAP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
enum ProgressKind {
    Erase,
    Insert,
    Replace,
    None,
}

fn erase_grapheme_count(text: &str) -> usize {
    text.graphemes(true).count()
}

#[derive(Debug, Error)]
pub enum WlrootsError {
    #[error("could not connect to Wayland: {0}")]
    Connect(#[from] wayland_client::ConnectError),
    #[error("Wayland dispatch failed: {0}")]
    Dispatch(#[from] wayland_client::DispatchError),
    #[error("compositor does not advertise {0}")]
    MissingGlobal(&'static str),
    #[error("Wayland seat selection failed: {0}")]
    SeatSelection(#[from] WaylandSeatSelectionError),
    #[error("the selected Wayland seat disappeared")]
    SeatRemoved,
    #[error("could not create keymap: {0}")]
    Keymap(std::io::Error),
    #[error("text contains unsupported control character U+{0:04X}")]
    ControlCharacter(u32),
    #[error("text contains {length} characters; maximum is {maximum}")]
    TextTooLong { length: usize, maximum: usize },
    #[error("text contains {count} unique characters; maximum is {maximum}")]
    TooManyUniqueCharacters { count: usize, maximum: usize },
    #[error("Wayland flush failed: {0}")]
    Flush(String),
    #[error("Wayland startup timed out: {0}")]
    Timeout(String),
    #[error("Wayland transport failed: {0}")]
    Transport(String),
    #[error("output interrupted by a failed safety checkpoint: {0}")]
    Interrupted(String),
    #[error("wlroots key-event output only supports unmodified Backspace")]
    UnsupportedKeyEvent,
}

impl WlrootsError {
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Connect(_)
                | Self::Dispatch(_)
                | Self::Flush(_)
                | Self::Timeout(_)
                | Self::Transport(_)
                | Self::SeatRemoved
        )
    }
}

fn validate_key_event(keycode: u32, modifiers: Modifiers) -> Result<(), WlrootsError> {
    if keycode != BACKSPACE_EVDEV_KEYCODE
        || modifiers.ctrl
        || modifiers.alt
        || modifiers.shift
        || modifiers.super_key
    {
        return Err(WlrootsError::UnsupportedKeyEvent);
    }
    Ok(())
}

struct State {
    seat: Option<WlSeat>,
    seat_global_name: Option<u32>,
    seats: Vec<SeatCandidate>,
    registry: Option<wl_registry::WlRegistry>,
    seat_lost: bool,
    manager: Option<ZwpVirtualKeyboardManagerV1>,
    roundtrip_done: bool,
}

struct SeatCandidate {
    global_name: u32,
    proxy: WlSeat,
    name: Option<String>,
    has_keyboard: bool,
}

fn discover_registry(
    connection: &Connection,
    event_queue: &mut EventQueue<State>,
    state: &mut State,
) -> Result<(), WlrootsError> {
    let registry = connection.display().get_registry(&event_queue.handle(), ());
    state.registry = Some(registry);
    roundtrip_with_timeout(connection, event_queue, state, INITIAL_ROUNDTRIP_TIMEOUT)?;
    roundtrip_with_timeout(connection, event_queue, state, INITIAL_ROUNDTRIP_TIMEOUT)?;
    let candidates: Vec<_> = state
        .seats
        .iter()
        .map(|seat| WaylandSeatCandidate {
            name: seat.name.as_deref(),
            has_keyboard: seat.has_keyboard,
        })
        .collect();
    let preferred = std::env::var("WAYEXPAND_SEAT").ok();
    let selected = select_wayland_seat(&candidates, preferred.as_deref())?;
    let seat = state
        .seats
        .get(selected)
        .ok_or(WlrootsError::MissingGlobal("wl_seat"))?;
    state.seat_global_name = Some(seat.global_name);
    state.seat = Some(seat.proxy.clone());
    Ok(())
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_seat" => {
                    let proxy = registry.bind(name, version.min(7), qh, name);
                    state.seats.push(SeatCandidate {
                        global_name: name,
                        proxy,
                        name: None,
                        has_keyboard: false,
                    });
                }
                "zwp_virtual_keyboard_manager_v1" if state.manager.is_none() => {
                    state.manager = Some(registry.bind(name, version.min(1), qh, ()))
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if state.seat_global_name == Some(name) {
                    state.seat_lost = true;
                    state.seat = None;
                }
                state.seats.retain(|seat| seat.global_name != name);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.roundtrip_done = true;
        }
    }
}

impl Dispatch<WlSeat, u32> for State {
    fn event(
        state: &mut Self,
        _: &WlSeat,
        event: wayland_client::protocol::wl_seat::Event,
        global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(seat) = state
            .seats
            .iter_mut()
            .find(|seat| seat.global_name == *global_name)
        else {
            return;
        };
        match event {
            wayland_client::protocol::wl_seat::Event::Name { name } => seat.name = Some(name),
            wayland_client::protocol::wl_seat::Event::Capabilities { capabilities } => {
                seat.has_keyboard = matches!(capabilities, wayland_client::WEnum::Value(value) if value.contains(wayland_client::protocol::wl_seat::Capability::Keyboard));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

pub struct WlrootsInjector {
    connection: Connection,
    event_queue: EventQueue<State>,
    state: State,
    keyboard: ZwpVirtualKeyboardV1,
    keymap: Option<File>,
    mappings: HashMap<char, u32>,
    minimal_keymap: File,
    checkpoint: OutputCheckpoint,
}

impl WlrootsInjector {
    /// Probe globals without creating a virtual keyboard object.
    pub fn probe() -> Result<(), WlrootsError> {
        let connection = Connection::connect_to_env()?;
        let mut event_queue = connection.new_event_queue();
        let mut state = State {
            seat: None,
            seat_global_name: None,
            seats: Vec::new(),
            registry: None,
            seat_lost: false,
            manager: None,
            roundtrip_done: false,
        };
        discover_registry(&connection, &mut event_queue, &mut state)?;
        state.seat.ok_or(WlrootsError::MissingGlobal("wl_seat"))?;
        state.manager.ok_or(WlrootsError::MissingGlobal(
            "zwp_virtual_keyboard_manager_v1",
        ))?;
        Ok(())
    }

    pub fn connect() -> Result<Self, WlrootsError> {
        let connection = Connection::connect_to_env()?;
        let mut event_queue = connection.new_event_queue();
        let qh = event_queue.handle();
        let mut state = State {
            seat: None,
            seat_global_name: None,
            seats: Vec::new(),
            registry: None,
            seat_lost: false,
            manager: None,
            roundtrip_done: false,
        };
        discover_registry(&connection, &mut event_queue, &mut state)?;
        let seat = state
            .seat
            .clone()
            .ok_or(WlrootsError::MissingGlobal("wl_seat"))?;
        let manager = state.manager.clone().ok_or(WlrootsError::MissingGlobal(
            "zwp_virtual_keyboard_manager_v1",
        ))?;
        let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());
        connection
            .flush()
            .map_err(|error| WlrootsError::Flush(error.to_string()))?;
        let minimal_keymap = create_minimal_keymap()?;
        Ok(Self {
            connection,
            event_queue,
            state,
            keyboard,
            keymap: None,
            mappings: HashMap::new(),
            minimal_keymap,
            checkpoint: OutputCheckpoint::default(),
        })
    }

    fn upload_keymap(&mut self, chars: impl Iterator<Item = char>) -> Result<(), WlrootsError> {
        let chars: Vec<char> = chars.collect();
        if self.keymap.is_some() && keymap_covers(&self.mappings, &chars) {
            return Ok(());
        }
        let (keymap, mappings) = build_keymap(chars.into_iter())?;
        self.mappings = mappings;
        let mut file = tempfile_keymap()?;
        file.write_all(keymap.as_bytes())
            .map_err(WlrootsError::Keymap)?;
        file.write_all(&[0]).map_err(WlrootsError::Keymap)?;
        file.flush().map_err(WlrootsError::Keymap)?;
        file.seek(SeekFrom::Start(0))
            .map_err(WlrootsError::Keymap)?;
        let size = file.metadata().map_err(WlrootsError::Keymap)?.len() as u32;
        self.keyboard
            .keymap(wl_keyboard::KeymapFormat::XkbV1.into(), file.as_fd(), size);
        self.keymap = Some(file);
        self.connection
            .flush()
            .map_err(|error| WlrootsError::Flush(error.to_string()))
    }

    fn send_minimal_keymap(&mut self) -> Result<(), WlrootsError> {
        self.mappings.clear();
        self.minimal_keymap
            .seek(SeekFrom::Start(0))
            .map_err(WlrootsError::Keymap)?;
        let size = self
            .minimal_keymap
            .metadata()
            .map_err(WlrootsError::Keymap)?
            .len() as u32;
        self.keyboard.keymap(
            wl_keyboard::KeymapFormat::XkbV1.into(),
            self.minimal_keymap.as_fd(),
            size,
        );
        self.keymap = None;
        self.connection
            .flush()
            .map_err(|error| WlrootsError::Flush(error.to_string()))
    }

    /// Prepare a fixed ASCII keymap for the E2E virtual keyboard that plays
    /// the physical user. Keeping that keymap stable lets input-method tests
    /// model successive keystrokes without introducing artificial keymap
    /// generation changes between chunks of text.
    #[doc(hidden)]
    pub fn prepare_stable_typist_keymap(&mut self) -> Result<(), InjectorError> {
        let result = self.upload_keymap((b' '..=b'~').map(char::from));
        result.map_err(|error| InjectorError {
            backend: BACKEND_NAME,
            message: error.to_string(),
            retryable: error.is_retryable(),
        })
    }

    fn send_keys<I>(&mut self, keycodes: I, progress_kind: ProgressKind) -> Result<(), WlrootsError>
    where
        I: IntoIterator<Item = u32>,
    {
        let checkpoint = &self.checkpoint;
        let progress_checkpoint = checkpoint.clone();
        let keyboard = &self.keyboard;
        let connection = &self.connection;
        let event_queue = &mut self.event_queue;
        let state = &mut self.state;
        send_checked_key_sequence(
            keycodes,
            || checkpoint.check().map_err(WlrootsError::Interrupted),
            |keycode| {
                let key = wire_keycode(keycode);
                keyboard.key(0, key, wl_keyboard::KeyState::Pressed.into());
                keyboard.key(0, key, wl_keyboard::KeyState::Released.into());
                connection
                    .flush()
                    .map_err(|error| WlrootsError::Flush(error.to_string()))?;
                event_queue.dispatch_pending(state)?;
                if state.seat_lost {
                    return Err(WlrootsError::SeatRemoved);
                }
                match progress_kind {
                    ProgressKind::Erase => progress_checkpoint.record_erasure(1),
                    ProgressKind::Insert => progress_checkpoint.record_insertion(1),
                    ProgressKind::Replace if keycode == BACKSPACE_KEYCODE => {
                        progress_checkpoint.record_erasure(1)
                    }
                    ProgressKind::Replace => progress_checkpoint.record_insertion(1),
                    ProgressKind::None => {}
                }
                Ok(())
            },
        )
    }
}

fn send_checked_key_sequence(
    keycodes: impl IntoIterator<Item = u32>,
    mut check: impl FnMut() -> Result<(), WlrootsError>,
    mut send: impl FnMut(u32) -> Result<(), WlrootsError>,
) -> Result<(), WlrootsError> {
    for keycode in keycodes {
        check()?;
        send(keycode)?;
    }
    Ok(())
}

fn roundtrip_with_timeout(
    connection: &Connection,
    event_queue: &mut EventQueue<State>,
    state: &mut State,
    timeout: Duration,
) -> Result<(), WlrootsError> {
    let qh = event_queue.handle();
    state.roundtrip_done = false;
    connection.display().sync(&qh, ());
    connection
        .flush()
        .map_err(|error| WlrootsError::Flush(error.to_string()))?;
    let deadline = Instant::now() + timeout;

    while !state.roundtrip_done {
        event_queue.dispatch_pending(state)?;
        if state.roundtrip_done {
            break;
        }
        let Some(guard) = connection.prepare_read() else {
            continue;
        };
        wait_for_readable(guard.connection_fd(), deadline)?;
        guard
            .read()
            .map_err(|error| WlrootsError::Transport(error.to_string()))?;
    }
    Ok(())
}

fn wait_for_readable(fd: BorrowedFd<'_>, deadline: Instant) -> Result<(), WlrootsError> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(WlrootsError::Timeout(
                "Wayland registry roundtrip timed out".into(),
            ));
        }
        let timeout = rustix::event::Timespec {
            tv_sec: remaining.as_secs().try_into().unwrap_or(i64::MAX),
            tv_nsec: remaining.subsec_nanos().into(),
        };
        let mut fds = [rustix::event::PollFd::new(
            &fd,
            rustix::event::PollFlags::IN
                | rustix::event::PollFlags::ERR
                | rustix::event::PollFlags::HUP
                | rustix::event::PollFlags::NVAL,
        )];
        let ready = match rustix::event::poll(&mut fds, Some(&timeout)) {
            // Interrupted by a handled signal: wait out the rest of the deadline.
            Err(rustix::io::Errno::INTR) => continue,
            result => result.map_err(|error| WlrootsError::Transport(error.to_string()))?,
        };
        if ready == 0 {
            return Err(WlrootsError::Timeout(
                "Wayland registry roundtrip timed out".into(),
            ));
        }
        let revents = fds[0].revents();
        if revents.intersects(
            rustix::event::PollFlags::ERR
                | rustix::event::PollFlags::HUP
                | rustix::event::PollFlags::NVAL,
        ) {
            return Err(WlrootsError::Transport(format!(
                "Wayland connection became unavailable ({revents:?})"
            )));
        }
        return Ok(());
    }
}

fn tempfile_keymap() -> Result<File, WlrootsError> {
    let sequence = KEYMAP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "wayexpand-keymap-{}-{sequence}",
        std::process::id()
    ));
    let file = OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .open(&path)
        .map_err(WlrootsError::Keymap)?;
    let _ = std::fs::remove_file(path);
    Ok(file)
}

fn create_minimal_keymap() -> Result<File, WlrootsError> {
    let (mut keymap, _) = build_keymap(std::iter::empty())?;
    // `inject_key_event` accepts Linux evdev codes. A BackSpace event is
    // evdev 14, which clients decode as XKB keycode 22. Keep that physical
    // key in the small map used by the E2E held-key path; the synthetic text
    // map's reserved XKB keycode 9 is only for generated output.
    let keycodes_end = keymap.find("\n };\nxkb_symbols").ok_or_else(|| {
        WlrootsError::Transport("generated keymap has no keycodes section".into())
    })?;
    keymap.insert_str(keycodes_end, " <K22> = 22;\n");
    let symbols_start = keymap
        .find("xkb_symbols")
        .map(|start| start + "xkb_symbols".len())
        .ok_or_else(|| WlrootsError::Transport("generated keymap has no symbols section".into()))?;
    let symbols_end = keymap[symbols_start..]
        .find("\n };\n xkb_types")
        .map(|index| symbols_start + index)
        .ok_or_else(|| WlrootsError::Transport("generated keymap has no symbols section".into()))?;
    keymap.insert_str(symbols_end, " key <K22> { [ BackSpace ] };\n");
    let mut file = tempfile_keymap()?;
    file.write_all(keymap.as_bytes())
        .map_err(WlrootsError::Keymap)?;
    file.write_all(&[0]).map_err(WlrootsError::Keymap)?;
    file.flush().map_err(WlrootsError::Keymap)?;
    file.seek(SeekFrom::Start(0))
        .map_err(WlrootsError::Keymap)?;
    Ok(file)
}

impl TextInjector for WlrootsInjector {
    fn set_output_checkpoint(&mut self, checkpoint: OutputCheckpoint) {
        self.checkpoint = checkpoint;
    }

    fn reset_output_progress(&mut self) {
        self.checkpoint.reset_progress();
    }

    fn output_progress(&self) -> wayexpand_core::OutputProgress {
        self.checkpoint.progress()
    }

    fn name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn capabilities(&self) -> InjectorCapabilities {
        InjectorCapabilities {
            clipboard_assisted_replace: false,
            insertion_mode: "wlroots virtual-keyboard key synthesis",
            max_text_chars: 0,
            expected_throughput_chars_per_sec: None,
            atomic_replace: false,
            // Backspaces are sent without seeing the target's text.
            replacement_guarantee: wayexpand_core::ReplacementGuarantee::BestEffort,
            // Each output builds and uploads its own keymap with a Unicode
            // keysym per character, so any non-control character is typed
            // independently of the user's keyboard layout.
            full_unicode: true,
            layout_checked_text: false,
            cursor_reposition: true,
            key_passthrough: false,
            checkpoints_show_progress: false,
        }
    }

    fn uses_paced_synthetic_output(&self) -> bool {
        true
    }

    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        self.send_minimal_keymap().map_err(|error| InjectorError {
            backend: BACKEND_NAME,
            message: error.to_string(),
            retryable: error.is_retryable(),
        })?;
        self.send_keys(
            std::iter::repeat_n(BACKSPACE_KEYCODE, erase_grapheme_count(trigger)),
            ProgressKind::Erase,
        )
        .map_err(|error| InjectorError {
            backend: BACKEND_NAME,
            message: error.to_string(),
            retryable: error.is_retryable(),
        })
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        self.upload_keymap(text.chars())
            .map_err(|error| InjectorError {
                backend: BACKEND_NAME,
                message: error.to_string(),
                retryable: error.is_retryable(),
            })?;
        let keycodes: Vec<_> = text
            .chars()
            .map(|character| self.mappings[&character])
            .collect();
        self.send_keys(keycodes, ProgressKind::Insert)
            .map_err(|error| InjectorError {
                backend: BACKEND_NAME,
                message: error.to_string(),
                retryable: error.is_retryable(),
            })
    }

    fn replace(&mut self, trigger: &str, text: &str) -> Result<(), InjectorError> {
        // Build and upload the complete keymap before sending any destructive
        // BackSpace events. This ordering keeps output-limit, keycode-range,
        // and keymap-file failures from erasing user content.
        self.upload_keymap(text.chars())
            .map_err(|error| InjectorError {
                backend: BACKEND_NAME,
                message: error.to_string(),
                retryable: error.is_retryable(),
            })?;
        let mut keycodes = vec![BACKSPACE_KEYCODE; erase_grapheme_count(trigger)];
        keycodes.extend(text.chars().map(|character| self.mappings[&character]));
        self.send_keys(keycodes, ProgressKind::Replace)
            .map_err(|error| InjectorError {
                backend: BACKEND_NAME,
                message: error.to_string(),
                retryable: error.is_retryable(),
            })
    }

    fn move_cursor_left(&mut self, count: usize) -> Result<(), InjectorError> {
        self.send_minimal_keymap().map_err(|error| InjectorError {
            backend: BACKEND_NAME,
            message: error.to_string(),
            retryable: error.is_retryable(),
        })?;
        self.send_keys(std::iter::repeat_n(LEFT_KEYCODE, count), ProgressKind::None)
            .map_err(|error| InjectorError {
                backend: BACKEND_NAME,
                message: error.to_string(),
                retryable: error.is_retryable(),
            })
    }

    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError> {
        if keycode != BACKSPACE_EVDEV_KEYCODE {
            return Err(InjectorError {
                backend: BACKEND_NAME,
                message: WlrootsError::UnsupportedKeyEvent.to_string(),
                retryable: false,
            });
        }
        let pressed = self.inject_key_event(keycode, Modifiers::default(), KeyEventState::Pressed);
        // A failed flush can happen after the compositor received the press,
        // so always attempt key-up and retry it once before reporting failure.
        let released =
            self.inject_key_event(keycode, Modifiers::default(), KeyEventState::Released);
        let release_error = released.err().and_then(|first| {
            self.inject_key_event(keycode, Modifiers::default(), KeyEventState::Released)
                .err()
                .map(|retry| {
                    format!(
                        "{}; key release retry failed: {}",
                        first.message, retry.message
                    )
                })
        });
        if let Err(mut error) = pressed {
            if let Some(release_error) = release_error {
                error.message = format!("{}; {}", error.message, release_error);
                error.retryable = true;
            }
            return Err(error);
        }
        if let Some(message) = release_error {
            return Err(InjectorError {
                backend: BACKEND_NAME,
                message,
                retryable: true,
            });
        }
        Ok(())
    }

    fn inject_key_event(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
        state: KeyEventState,
    ) -> Result<(), InjectorError> {
        let result = (|| {
            validate_key_event(keycode, modifiers)?;
            // Generated text maps already include Backspace. Replacing a
            // live virtual keyboard's keymap in the middle of input resets
            // compositor/input-method state and can invalidate a partial
            // trigger. Use the minimal map only for a fresh injector.
            if self.keymap.is_none() {
                self.send_minimal_keymap()?;
            }
            self.keyboard.key(
                0,
                // TextInjector's low-level key-event API uses Linux evdev
                // keycodes. Unlike generated XKB output keycodes above, the
                // protocol request must not subtract the XKB offset.
                keycode,
                match state {
                    KeyEventState::Pressed => wl_keyboard::KeyState::Pressed.into(),
                    KeyEventState::Released => wl_keyboard::KeyState::Released.into(),
                },
            );
            self.connection
                .flush()
                .map_err(|error| WlrootsError::Flush(error.to_string()))?;
            self.event_queue.dispatch_pending(&mut self.state)?;
            if self.state.seat_lost {
                return Err(WlrootsError::SeatRemoved);
            }
            Ok(())
        })();
        result.map_err(|error: WlrootsError| InjectorError {
            backend: BACKEND_NAME,
            message: error.to_string(),
            retryable: error.is_retryable(),
        })
    }
}

/// The evdev code to send for an XKB keycode of the generated keymap.
fn wire_keycode(keycode: u32) -> u32 {
    keycode - XKB_EVDEV_OFFSET
}

fn keymap_covers(mappings: &HashMap<char, u32>, chars: &[char]) -> bool {
    chars
        .iter()
        .all(|character| mappings.contains_key(character))
}

fn build_keymap(
    chars: impl Iterator<Item = char>,
) -> Result<(String, HashMap<char, u32>), WlrootsError> {
    let mut mappings = HashMap::new();
    let mut next_keycode = FIRST_DYNAMIC_KEYCODE;
    let mut character_count = 0;
    let mut keycodes = String::from(
        "xkb_keymap {\n xkb_keycodes \"(unnamed)\" { minimum = 8; maximum = 255;\n <K9> = 9;\n <K10> = 10;\n <K22> = 22;\n",
    );
    let mut symbols = String::from(
        "xkb_symbols \"(unnamed)\" {\n key <K9> { [ BackSpace ] };\n key <K10> { [ Left ] };\n key <K22> { [ BackSpace ] };\n",
    );
    for character in chars {
        character_count += 1;
        if character_count > MAX_OUTPUT_CHARS {
            return Err(WlrootsError::TextTooLong {
                length: character_count,
                maximum: MAX_OUTPUT_CHARS,
            });
        }
        if character.is_control() && !matches!(character, '\n' | '\r' | '\t') {
            return Err(WlrootsError::ControlCharacter(character as u32));
        }
        if mappings.contains_key(&character) {
            continue;
        }
        if mappings.len() >= MAX_UNIQUE_OUTPUT_CHARS {
            return Err(WlrootsError::TooManyUniqueCharacters {
                count: mappings.len() + 1,
                maximum: MAX_UNIQUE_OUTPUT_CHARS,
            });
        }
        let keycode = next_keycode;
        next_keycode += 1;
        mappings.insert(character, keycode);
        keycodes.push_str(&format!(" <K{keycode}> = {keycode};\n"));
        let keysym = match character {
            '\n' | '\r' => "Return".to_string(),
            '\t' => "Tab".to_string(),
            ' ' => "space".to_string(),
            character => format!("U{:X}", character as u32),
        };
        symbols.push_str(&format!(" key <K{keycode}> {{ [ {keysym} ] }};\n"));
    }
    keycodes.push_str(" };\n");
    symbols.push_str(" };\n xkb_types \"(unnamed)\" { include \"complete\" };\n xkb_compatibility \"(unnamed)\" { include \"complete\" };\n};\n");
    keycodes.push_str(&symbols);
    Ok((keycodes, mappings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_key_events_are_limited_to_unmodified_backspace() {
        assert!(validate_key_event(BACKSPACE_EVDEV_KEYCODE, Modifiers::default()).is_ok());
        for keycode in [0, 13, BACKSPACE_EVDEV_KEYCODE + 1] {
            assert!(matches!(
                validate_key_event(keycode, Modifiers::default()),
                Err(WlrootsError::UnsupportedKeyEvent)
            ));
        }
        for modifiers in [
            Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            Modifiers {
                super_key: true,
                ..Modifiers::default()
            },
        ] {
            assert!(matches!(
                validate_key_event(BACKSPACE_EVDEV_KEYCODE, modifiers),
                Err(WlrootsError::UnsupportedKeyEvent)
            ));
        }
    }
    use std::{
        io::Read,
        os::unix::net::UnixStream,
        time::{Duration, Instant},
    };

    #[test]
    fn erase_count_treats_decomposed_accent_and_devanagari_as_one() {
        for grapheme in ["e\u{301}", "ü", "u\u{308}", "👍🏽", "👩‍💻", "क्ष", "क्‍ष"]
        {
            assert_eq!(erase_grapheme_count(grapheme), 1, "{grapheme:?}");
        }
    }

    #[test]
    fn checked_key_sequence_stops_before_sending_after_checkpoint_failure() {
        let mut checks = 0;
        let mut sent = Vec::new();
        let result = send_checked_key_sequence(
            [BACKSPACE_KEYCODE, 11, 12],
            || {
                checks += 1;
                if checks == 2 {
                    Err(WlrootsError::Interrupted("focus changed".into()))
                } else {
                    Ok(())
                }
            },
            |key| {
                sent.push(key);
                Ok(())
            },
        );

        assert!(matches!(result, Err(WlrootsError::Interrupted(_))));
        assert_eq!(sent, [BACKSPACE_KEYCODE]);
    }

    #[test]
    fn checked_key_sequence_stops_after_a_mid_replacement_send_failure() {
        let mut sent = Vec::new();
        let result = send_checked_key_sequence(
            [BACKSPACE_KEYCODE, 11, 12, 13],
            || Ok(()),
            |key| {
                sent.push(key);
                if key == 11 {
                    Err(WlrootsError::Transport("injected flush failure".into()))
                } else {
                    Ok(())
                }
            },
        );

        assert!(
            matches!(result, Err(WlrootsError::Transport(message)) if message == "injected flush failure")
        );
        assert_eq!(sent, [BACKSPACE_KEYCODE, 11]);
    }

    #[test]
    fn keymap_contains_unicode_and_control_symbols() {
        let (keymap, mappings) = build_keymap("a🙂\n".chars()).unwrap();
        assert_eq!(mappings.len(), 3);
        assert!(keymap.contains("[ U61 ]"));
        assert!(keymap.contains("[ U1F642 ]"));
        assert!(keymap.contains("[ Return ]"));
        assert!(keymap.contains("[ BackSpace ]"));
        assert!(keymap.contains("[ Left ]"));
    }

    #[test]
    fn stable_typist_keymap_covers_successive_ascii_chunks() {
        let (_, mappings) = build_keymap((b' '..=b'~').map(char::from)).unwrap();
        assert!(keymap_covers(&mappings, &['s', 'i', 'k']));
        assert!(keymap_covers(&mappings, &['g']));
        assert!(!keymap_covers(&mappings, &['λ']));
    }

    #[test]
    fn generated_keymap_encodes_space_as_the_space_keysym() {
        let (text, mappings) = build_keymap(" ".chars()).unwrap();
        let keymap = xkbcommon_rs::Keymap::new_from_string(
            xkbcommon_rs::Context::new(0).unwrap(),
            &text,
            xkbcommon_rs::KeymapFormat::TextV1,
            0,
        )
        .unwrap();
        let state = xkbcommon_rs::State::new(keymap);
        let keysym = state.key_get_one_sym(mappings[&' ']).unwrap();
        // X11 keysym value for `space`; a Unicode U+0020 keysym is not a
        // reliable substitute for the named whitespace key in IM handling.
        assert_eq!(keysym.raw(), 0x20);
    }

    /// A client adds 8 to each wire keycode before looking it up in the
    /// keymap. Before this was enforced, every key landed 8 entries too
    /// high: BackSpace never erased and text came out wrong.
    #[test]
    fn wire_keycodes_select_the_intended_keymap_entries() {
        let (keymap, mappings) = build_keymap("a🙂\n".chars()).unwrap();
        let symbol_at = |wire: u32| {
            let name = format!("<K{}>", wire + 8);
            assert!(
                keymap.contains(&format!(" {name} = {};", wire + 8)),
                "{name} is not defined"
            );
            let entry = format!(" key {name} {{ [ ");
            let start = keymap.find(&entry).expect("symbols entry") + entry.len();
            keymap[start..].split(' ').next().unwrap().to_owned()
        };
        assert_eq!(symbol_at(wire_keycode(BACKSPACE_KEYCODE)), "BackSpace");
        // Raw pass-through arrives using Linux's Backspace evdev code (14),
        // which clients translate to XKB keycode 22. The same virtual-device
        // keymap must decode both this path and WayExpand's synthetic erase.
        assert_eq!(symbol_at(BACKSPACE_EVDEV_KEYCODE), "BackSpace");
        assert_eq!(symbol_at(wire_keycode(LEFT_KEYCODE)), "Left");
        assert_eq!(symbol_at(wire_keycode(mappings[&'a'])), "U61");
        assert_eq!(symbol_at(wire_keycode(mappings[&'🙂'])), "U1F642");
        assert_eq!(symbol_at(wire_keycode(mappings[&'\n'])), "Return");
        // Evdev 0 is KEY_RESERVED; nothing may be sent as it.
        assert!(mappings
            .values()
            .chain([&BACKSPACE_KEYCODE, &LEFT_KEYCODE])
            .all(|&keycode| wire_keycode(keycode) >= 1));
    }

    #[test]
    fn generated_keymap_is_accepted_by_xkbcommon() {
        let (keymap, _) = build_keymap("a🙂\n\t".chars()).unwrap();
        let compiled = xkbcommon_rs::Keymap::new_from_string(
            xkbcommon_rs::Context::new(0).unwrap(),
            &keymap,
            xkbcommon_rs::KeymapFormat::TextV1,
            0,
        );
        assert!(compiled.is_ok(), "generated XKB keymap must compile");
    }

    #[test]
    fn minimal_keymap_decodes_raw_evdev_backspace() {
        let mut file = create_minimal_keymap().unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert!(text.contains("<K22> = 22;"));
        assert!(text.contains("key <K22> { [ BackSpace ] };"));
        let result = xkbcommon_rs::Keymap::new_from_string(
            xkbcommon_rs::Context::new(0).unwrap(),
            &text,
            xkbcommon_rs::KeymapFormat::TextV1,
            0,
        );
        assert!(
            result.is_ok(),
            "minimal pass-through keymap: {:?}",
            result.err()
        );
    }

    #[test]
    fn unsupported_controls_are_rejected() {
        assert!(matches!(
            build_keymap("\u{0001}".chars()),
            Err(WlrootsError::ControlCharacter(1))
        ));
    }

    #[test]
    fn oversized_output_is_rejected_before_keymap_generation() {
        assert!(matches!(
            build_keymap("a".repeat(MAX_OUTPUT_CHARS + 1).chars()),
            Err(WlrootsError::TextTooLong { .. })
        ));
    }

    #[test]
    fn too_many_unique_output_characters_are_rejected_before_keymap_generation() {
        let output: String = (0x1000..)
            .filter_map(char::from_u32)
            .take(MAX_UNIQUE_OUTPUT_CHARS + 1)
            .collect();
        assert!(matches!(
            build_keymap(output.chars()),
            Err(WlrootsError::TooManyUniqueCharacters { count, maximum })
                if count == MAX_UNIQUE_OUTPUT_CHARS + 1
                    && maximum == MAX_UNIQUE_OUTPUT_CHARS
        ));
    }

    #[test]
    fn startup_roundtrip_has_a_bounded_deadline() {
        assert_eq!(INITIAL_ROUNDTRIP_TIMEOUT, Duration::from_secs(5));
    }

    #[test]
    fn idle_roundtrip_waits_until_the_requested_deadline() {
        let (_server, client) = UnixStream::pair().unwrap();
        let timeout = Duration::from_millis(25);
        let started = Instant::now();
        let error = wait_for_readable(client.as_fd(), started + timeout).unwrap_err();

        assert!(matches!(error, WlrootsError::Timeout(_)));
        assert!(started.elapsed() >= Duration::from_millis(15));
    }

    #[test]
    fn disconnected_roundtrip_fails_fast_and_is_retryable() {
        let (mut server, client) = UnixStream::pair().unwrap();
        let server_thread = std::thread::spawn(move || {
            let mut request = [0_u8; 4096];
            let _ = server.read(&mut request);
        });
        let connection = Connection::from_socket(client).unwrap();
        let mut event_queue = connection.new_event_queue();
        let mut state = State {
            seat: None,
            seat_global_name: None,
            seats: Vec::new(),
            registry: None,
            seat_lost: false,
            manager: None,
            roundtrip_done: false,
        };
        let started = Instant::now();
        let error = roundtrip_with_timeout(
            &connection,
            &mut event_queue,
            &mut state,
            Duration::from_secs(1),
        )
        .unwrap_err();

        assert!(
            error.is_retryable(),
            "disconnected error must be retryable: {error:?}"
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        drop(event_queue);
        drop(connection);
        server_thread.join().unwrap();
    }

    #[test]
    fn transport_failures_are_retryable_but_keymap_errors_are_not() {
        assert!(WlrootsError::Transport("closed".into()).is_retryable());
        assert!(WlrootsError::Timeout("startup".into()).is_retryable());
        assert!(!WlrootsError::ControlCharacter(1).is_retryable());
        assert!(!WlrootsError::MissingGlobal("wl_seat").is_retryable());
    }
}
