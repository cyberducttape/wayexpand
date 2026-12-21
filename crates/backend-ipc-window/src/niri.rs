//! niri focused-window tracker over `$NIRI_SOCKET`.
//!
//! niri's IPC is newline-delimited JSON: one request line, one reply line
//! (`{"Ok": ...}` or `{"Err": "..."}`). After an `"EventStream"` request
//! the socket carries one event per line, starting with a replay of the
//! full state: the window list, the overview state and, always last, the
//! configuration status (`ConfigLoaded`), which marks the end of the focus
//! snapshot (newer versions may replay unrelated state after it).
//!
//! niri reports no focused window while a layer-shell surface (a launcher,
//! a lock screen) has keyboard focus, so those fail closed without extra
//! handling. The overview takes keyboard input for navigation while the
//! previously focused window stays flagged focused; it is treated as no
//! window too.
//!
//! The wire format is implemented here, not through the `niri-ipc` crate,
//! which is GPL-licensed. Unknown events and fields are ignored: niri adds
//! them in patch releases.

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::Value;
use wayexpand_core::{WindowContext, WindowIdentitySource, WindowTracker, WindowTrackerError};

use crate::{
    check_cancelled, connect_until, fill_until, lost, window_context, Filled, IpcWindowError,
};

const BACKEND_NAME: &str = "niri-ipc";
const SOCKET_ENV: &str = "NIRI_SOCKET";
/// Bound on one reply or event line; a full window list stays far below it.
const LINE_LIMIT: usize = 16 * 1024 * 1024;
/// Bound on the fresh snapshot taken right before non-atomic output.
const VERIFY_TIMEOUT: Duration = Duration::from_millis(200);

fn socket_path() -> Result<PathBuf, IpcWindowError> {
    std::env::var_os(SOCKET_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or(IpcWindowError::NotInSession(SOCKET_ENV, "niri"))
}

/// Remove and return one complete line from `buffer`.
fn take_line(buffer: &mut Vec<u8>) -> Option<Vec<u8>> {
    let end = buffer.iter().position(|byte| *byte == b'\n')?;
    let mut line: Vec<u8> = buffer.drain(..=end).collect();
    line.pop();
    Some(line)
}

fn read_line_until(
    stream: &mut UnixStream,
    buffer: &mut Vec<u8>,
    deadline: Instant,
) -> Result<Vec<u8>, IpcWindowError> {
    loop {
        if let Some(line) = take_line(buffer) {
            return Ok(line);
        }
        match fill_until(stream, buffer, deadline, LINE_LIMIT)? {
            Filled::Data => {}
            Filled::TimedOut => {
                return Err(IpcWindowError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "niri did not answer before the deadline",
                )))
            }
        }
    }
}

/// Unwrap `{"Ok": {"<variant>": value}}` (or `{"Ok": "<variant>"}` for unit
/// responses). A compositor error is reported without its text, which could
/// echo request details.
fn response(reply: &[u8], variant: &str) -> Result<Value, IpcWindowError> {
    let reply: Value = serde_json::from_slice(reply)
        .map_err(|error| IpcWindowError::Protocol(format!("reply is not JSON: {error}")))?;
    if reply.get("Err").is_some() {
        return Err(IpcWindowError::Protocol(format!(
            "niri refused the {variant} request"
        )));
    }
    match reply.get("Ok") {
        Some(Value::String(unit)) if unit == variant => Ok(Value::Null),
        Some(Value::Object(object)) => object
            .get(variant)
            .cloned()
            .ok_or_else(|| IpcWindowError::Protocol(format!("reply is not {variant}"))),
        _ => Err(IpcWindowError::Protocol(format!("reply is not {variant}"))),
    }
}

/// Send one request and wait until `deadline` for its reply.
fn exchange(
    stream: &mut UnixStream,
    buffer: &mut Vec<u8>,
    request: &str,
    variant: &str,
    deadline: Instant,
) -> Result<Value, IpcWindowError> {
    stream.set_write_timeout(Some(
        deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1)),
    ))?;
    stream.write_all(format!("\"{request}\"\n").as_bytes())?;
    let line = read_line_until(stream, buffer, deadline)?;
    response(&line, variant)
}

fn request_until(socket: &Path, request: &str, deadline: Instant) -> Result<Value, IpcWindowError> {
    let mut stream = connect_until(socket, deadline)?;
    exchange(&mut stream, &mut Vec::new(), request, request, deadline)
}

/// A window as niri reports it, reduced to what the tracker may keep.
#[derive(Debug, Clone, PartialEq)]
struct Window {
    app_id: Option<String>,
    /// Kept only when titles were requested.
    title: Option<String>,
    is_focused: bool,
}

fn malformed(what: &str) -> IpcWindowError {
    IpcWindowError::Protocol(format!("{what} is missing or malformed"))
}

/// Parse one window strictly. Focus decided from a partly understood window
/// list could authorize the wrong window, so a record without a usable ID or
/// focus flag is an error, never "not focused". Values are left out of
/// errors: they may be private.
fn parse_window(value: &Value, include_titles: bool) -> Result<(u64, Window), IpcWindowError> {
    let id = value
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| malformed("window ID"))?;
    let is_focused = value
        .get("is_focused")
        .and_then(Value::as_bool)
        .ok_or_else(|| malformed("window focus flag"))?;
    // niri sends null for a window that has not set one.
    let text = |key: &str| match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(malformed(key)),
    };
    let title = text("title")?;
    Ok((
        id,
        Window {
            app_id: text("app_id")?,
            title: title.filter(|_| include_titles),
            is_focused,
        },
    ))
}

/// What currently holds focus, as reported to the engine.
#[derive(Debug, Clone, PartialEq)]
struct Focused {
    context: Option<WindowContext>,
    identity: WindowIdentitySource,
}

impl Focused {
    fn nothing() -> Self {
        Self {
            context: None,
            identity: WindowIdentitySource::Unavailable,
        }
    }
}

fn describe(id: u64, window: &Window) -> Focused {
    let context = window_context(
        window.app_id.as_deref(),
        window.title.as_deref(),
        Some(id.to_string()),
    );
    let has_app_id = window
        .app_id
        .as_deref()
        .is_some_and(|app_id| !app_id.trim().is_empty());
    Focused {
        identity: if context.is_some() && has_app_id {
            WindowIdentitySource::DesktopFileName
        } else {
            WindowIdentitySource::Unavailable
        },
        context,
    }
}

/// niri's window and overview state, rebuilt from the event stream.
#[derive(Debug, Default)]
struct State {
    windows: HashMap<u64, Window>,
    focused: Option<u64>,
    overview_open: bool,
    windows_received: bool,
    overview_received: bool,
    /// The initial state replay has ended (`ConfigLoaded` arrived).
    synced: bool,
}

impl State {
    fn apply(&mut self, event: &Value, include_titles: bool) -> Result<(), IpcWindowError> {
        // niri sends each event as an object with exactly one member, named
        // after the event. More than one is malformed: acting on any member
        // would apply part of an event.
        let Some(object) = event.as_object() else {
            return Err(IpcWindowError::Protocol("event is not an object".into()));
        };
        let mut members = object.iter();
        let (Some((kind, body)), None) = (members.next(), members.next()) else {
            return Err(IpcWindowError::Protocol(
                "event does not have exactly one variant".into(),
            ));
        };
        match kind.as_str() {
            "WindowsChanged" => {
                let windows = body
                    .get("windows")
                    .and_then(Value::as_array)
                    .ok_or_else(|| IpcWindowError::Protocol("WindowsChanged has no list".into()))?;
                let mut parsed = HashMap::with_capacity(windows.len());
                for window in windows {
                    let (id, window) = parse_window(window, include_titles)?;
                    if parsed.insert(id, window).is_some() {
                        return Err(IpcWindowError::Protocol("duplicate window ID".into()));
                    }
                }
                self.windows = parsed;
                let mut focused = self
                    .windows
                    .iter()
                    .filter_map(|(id, window)| window.is_focused.then_some(*id));
                self.focused = match (focused.next(), focused.next()) {
                    (Some(id), None) => Some(id),
                    _ => None,
                };
                self.windows_received = true;
            }
            "WindowOpenedOrChanged" => {
                let window = body.get("window").ok_or_else(|| malformed("window"))?;
                let (id, window) = parse_window(window, include_titles)?;
                if window.is_focused {
                    self.focused = Some(id);
                } else if self.focused == Some(id) {
                    self.focused = None;
                }
                self.windows.insert(id, window);
            }
            "WindowClosed" => {
                let id = body
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| malformed("closed window ID"))?;
                self.windows.remove(&id);
                if self.focused == Some(id) {
                    self.focused = None;
                }
            }
            "WindowFocusChanged" => {
                // null: no window has focus.
                self.focused = match body.get("id") {
                    Some(Value::Null) => None,
                    Some(id) => Some(id.as_u64().ok_or_else(|| malformed("focused window ID"))?),
                    None => return Err(malformed("focused window ID")),
                };
            }
            "OverviewOpenedOrClosed" => {
                self.overview_open =
                    body.get("is_open")
                        .and_then(Value::as_bool)
                        .ok_or_else(|| {
                            IpcWindowError::Protocol("overview has no boolean state".into())
                        })?;
                self.overview_received = true;
            }
            "ConfigLoaded" => {
                if !self.windows_received || !self.overview_received {
                    return Err(IpcWindowError::Protocol("incomplete focus snapshot".into()));
                }
                self.synced = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn focused(&self) -> Focused {
        if self.overview_open {
            return Focused::nothing();
        }
        self.focused
            .and_then(|id| self.windows.get(&id).map(|window| describe(id, window)))
            .unwrap_or_else(Focused::nothing)
    }
}

pub struct NiriWindowTracker {
    events: UnixStream,
    buffer: Vec<u8>,
    include_titles: bool,
    state: State,
    current: Focused,
    pending: Option<Option<WindowContext>>,
}

impl NiriWindowTracker {
    /// A bounded, side-effect-free check that niri answers on `$NIRI_SOCKET`.
    pub fn probe() -> Result<(), IpcWindowError> {
        let version = request_until(
            &socket_path()?,
            "Version",
            Instant::now() + crate::REQUEST_TIMEOUT,
        )?;
        if version.as_str().is_none() {
            return Err(IpcWindowError::Protocol("Version is not a string".into()));
        }
        Ok(())
    }

    /// Fresh focused-window snapshot for the final safety check immediately
    /// before non-atomic output. The short deadline keeps compositor trouble
    /// from holding the output path.
    pub fn query_focused_window(
        include_titles: bool,
    ) -> Result<Option<WindowContext>, IpcWindowError> {
        Self::query_focused_window_at(&socket_path()?, include_titles)
    }

    fn query_focused_window_at(
        socket: &Path,
        include_titles: bool,
    ) -> Result<Option<WindowContext>, IpcWindowError> {
        // Separate OverviewState and FocusedWindow requests are processed
        // independently. A launcher or overview can take focus between the
        // replies. The stream replays both pieces of state together instead.
        let tracker = Self::connect_until(
            socket,
            None,
            include_titles,
            Instant::now() + VERIFY_TIMEOUT,
        )?;
        Ok(tracker.current.context)
    }

    pub fn new() -> Result<Self, IpcWindowError> {
        Self::new_cancellable_with_titles(None, false)
    }

    pub fn new_cancellable(cancelled: Option<&AtomicBool>) -> Result<Self, IpcWindowError> {
        Self::new_cancellable_with_titles(cancelled, false)
    }

    /// Titles are kept only when the configuration has a `title_contains`
    /// filter; app-ID matching needs none.
    pub fn new_with_titles(include_titles: bool) -> Result<Self, IpcWindowError> {
        Self::new_cancellable_with_titles(None, include_titles)
    }

    pub fn new_cancellable_with_titles(
        cancelled: Option<&AtomicBool>,
        include_titles: bool,
    ) -> Result<Self, IpcWindowError> {
        Self::connect(&socket_path()?, cancelled, include_titles)
    }

    fn connect(
        socket: &Path,
        cancelled: Option<&AtomicBool>,
        include_titles: bool,
    ) -> Result<Self, IpcWindowError> {
        Self::connect_until(
            socket,
            cancelled,
            include_titles,
            Instant::now() + crate::REQUEST_TIMEOUT,
        )
    }

    fn connect_until(
        socket: &Path,
        cancelled: Option<&AtomicBool>,
        include_titles: bool,
        deadline: Instant,
    ) -> Result<Self, IpcWindowError> {
        check_cancelled(cancelled)?;
        let mut events = connect_until(socket, deadline)?;
        let mut buffer = Vec::new();
        exchange(&mut events, &mut buffer, "EventStream", "Handled", deadline)
            .map_err(|_| IpcWindowError::SubscriptionRefused)?;
        let mut state = State::default();
        while !state.synced {
            check_cancelled(cancelled)?;
            let line = read_line_until(&mut events, &mut buffer, deadline)?;
            let event: Value = serde_json::from_slice(&line)
                .map_err(|error| IpcWindowError::Protocol(format!("event is not JSON: {error}")))?;
            state.apply(&event, include_titles)?;
        }
        let current = state.focused();
        Ok(Self {
            events,
            buffer,
            include_titles,
            pending: Some(current.context.clone()),
            state,
            current,
        })
    }

    /// Record the current focus and return it if it differs from what was
    /// last reported.
    fn refresh(&mut self) -> Option<Option<WindowContext>> {
        let next = self.state.focused();
        if next == self.current {
            return None;
        }
        self.current = next;
        Some(self.current.context.clone())
    }
}

impl WindowTracker for NiriWindowTracker {
    fn name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn identity_source(&self) -> WindowIdentitySource {
        self.current.identity
    }

    fn next_window_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<Option<WindowContext>>, WindowTrackerError> {
        if let Some(initial) = self.pending.take() {
            return Ok(Some(initial));
        }
        let deadline = Instant::now() + timeout;
        loop {
            while let Some(line) = take_line(&mut self.buffer) {
                let event: Value = serde_json::from_slice(&line)
                    .map_err(|error| lost(BACKEND_NAME, format!("bad event: {error}")))?;
                self.state
                    .apply(&event, self.include_titles)
                    .map_err(|error| lost(BACKEND_NAME, error.to_string()))?;
                if let Some(update) = self.refresh() {
                    return Ok(Some(update));
                }
            }
            match fill_until(&mut self.events, &mut self.buffer, deadline, LINE_LIMIT) {
                Ok(Filled::Data) => {}
                Ok(Filled::TimedOut) => return Ok(None),
                Err(error) => return Err(lost(BACKEND_NAME, error.to_string())),
            }
        }
    }
}

/// niri's keyboard layouts: the XKB layout names of its keymap, in group
/// order, and the active group. niri applies one keymap to every keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NiriKeyboardLayouts {
    pub names: Vec<String>,
    pub current_idx: u32,
}

/// Parse `{"names": [...], "current_idx": n}`. Anything unusable (no names,
/// an empty name, an index outside the list) is `None`: a layout guessed
/// from partial data would decode keys wrongly.
fn parse_keyboard_layouts(value: &Value) -> Option<NiriKeyboardLayouts> {
    let names = value
        .get("names")?
        .as_array()?
        .iter()
        .map(|name| name.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    let current_idx = u32::try_from(value.get("current_idx")?.as_u64()?).ok()?;
    (!names.is_empty()
        && names.iter().all(|name| !name.is_empty())
        && (current_idx as usize) < names.len())
    .then_some(NiriKeyboardLayouts { names, current_idx })
}

/// What one event did to the keyboard layouts.
#[derive(Debug, PartialEq, Eq)]
enum LayoutUpdate {
    Unchanged,
    Changed,
}

fn apply_layout_event(
    layouts: &mut Option<NiriKeyboardLayouts>,
    event: &Value,
) -> Result<LayoutUpdate, IpcWindowError> {
    let Some(object) = event.as_object() else {
        return Err(IpcWindowError::Protocol("event is not an object".into()));
    };
    let mut members = object.iter();
    let (Some((kind, body)), None) = (members.next(), members.next()) else {
        return Err(IpcWindowError::Protocol(
            "event does not have exactly one variant".into(),
        ));
    };
    let next = match kind.as_str() {
        "KeyboardLayoutsChanged" => body
            .get("keyboard_layouts")
            .and_then(parse_keyboard_layouts),
        "KeyboardLayoutSwitched" => {
            let index = body
                .get("idx")
                .and_then(Value::as_u64)
                .and_then(|index| u32::try_from(index).ok());
            // A switch only makes sense against known names; an index
            // outside them invalidates the layout until niri resends it.
            layouts.as_ref().and_then(|known| {
                index
                    .filter(|index| (*index as usize) < known.names.len())
                    .map(|current_idx| NiriKeyboardLayouts {
                        names: known.names.clone(),
                        current_idx,
                    })
            })
        }
        _ => return Ok(LayoutUpdate::Unchanged),
    };
    if *layouts == next {
        return Ok(LayoutUpdate::Unchanged);
    }
    *layouts = next;
    Ok(LayoutUpdate::Changed)
}

/// A subscription to niri's keyboard layout changes over its event stream.
/// The stream starts with a replay of the current state; the layouts are
/// `None` until niri reports them, and after any malformed or contradictory
/// report.
pub struct NiriKeyboardLayoutEvents {
    stream: UnixStream,
    buffer: Vec<u8>,
    layouts: Option<NiriKeyboardLayouts>,
}

impl NiriKeyboardLayoutEvents {
    pub fn subscribe(timeout: Duration) -> Result<Self, IpcWindowError> {
        Self::subscribe_at(&socket_path()?, timeout)
    }

    fn subscribe_at(socket: &Path, timeout: Duration) -> Result<Self, IpcWindowError> {
        let deadline = Instant::now() + timeout;
        let mut stream = connect_until(socket, deadline)?;
        let mut buffer = Vec::new();
        exchange(&mut stream, &mut buffer, "EventStream", "Handled", deadline)
            .map_err(|_| IpcWindowError::SubscriptionRefused)?;
        let mut events = Self {
            stream,
            buffer,
            layouts: None,
        };
        // Read the replay up to its end marker so the first `layouts()`
        // reflects niri's current state rather than nothing.
        loop {
            let line = read_line_until(&mut events.stream, &mut events.buffer, deadline)?;
            let event = parse_event(&line)?;
            apply_layout_event(&mut events.layouts, &event)?;
            if event.get("ConfigLoaded").is_some() {
                break;
            }
        }
        Ok(events)
    }

    pub fn layouts(&self) -> Option<&NiriKeyboardLayouts> {
        self.layouts.as_ref()
    }

    /// Wait until `deadline` for the next event. `Ok(true)` means the
    /// layouts changed; `Ok(false)` that the deadline passed or an
    /// unrelated event arrived. An error means the stream ended.
    pub fn next(&mut self, deadline: Instant) -> Result<bool, IpcWindowError> {
        loop {
            if let Some(line) = take_line(&mut self.buffer) {
                let event = parse_event(&line)?;
                return Ok(apply_layout_event(&mut self.layouts, &event)? == LayoutUpdate::Changed);
            }
            match fill_until(&mut self.stream, &mut self.buffer, deadline, LINE_LIMIT)? {
                Filled::Data => {}
                Filled::TimedOut => return Ok(false),
            }
        }
    }
}

fn parse_event(line: &[u8]) -> Result<Value, IpcWindowError> {
    serde_json::from_slice(line)
        .map_err(|error| IpcWindowError::Protocol(format!("event is not JSON: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use serde_json::json;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    fn window(id: u64, app_id: &str, title: &str, focused: bool) -> Value {
        json!({
            "id": id, "title": title, "app_id": app_id, "pid": 1,
            "workspace_id": 1, "is_focused": focused, "is_floating": false,
            "is_urgent": false, "some_future_field": true
        })
    }

    fn line(value: Value) -> String {
        format!("{value}\n")
    }

    /// A niri that answers one EventStream request with `initial`, then
    /// sends each of `later` in turn.
    fn fake_niri(dir: &TempDir, initial: Vec<Value>, later: Vec<Value>) -> PathBuf {
        let socket = dir.path().join("niri.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            assert_eq!(request, "\"EventStream\"\n");
            let mut stream = stream;
            stream
                .write_all(line(json!({"Ok": "Handled"})).as_bytes())
                .unwrap();
            for event in initial {
                stream.write_all(line(event).as_bytes()).unwrap();
            }
            for event in later {
                std::thread::sleep(Duration::from_millis(20));
                stream.write_all(line(event).as_bytes()).unwrap();
            }
            std::thread::sleep(Duration::from_secs(5));
        });
        socket
    }

    fn initial(windows: Vec<Value>) -> Vec<Value> {
        vec![
            json!({"WorkspacesChanged": {"workspaces": []}}),
            json!({"WindowsChanged": {"windows": windows}}),
            json!({"OverviewOpenedOrClosed": {"is_open": false}}),
            json!({"ConfigLoaded": {"failed": false}}),
        ]
    }

    fn next(tracker: &mut NiriWindowTracker) -> Option<Option<WindowContext>> {
        tracker.next_window_timeout(Duration::from_secs(2)).unwrap()
    }

    fn app(update: Option<Option<WindowContext>>) -> Option<String> {
        update
            .expect("an update")
            .and_then(|context| context.app_id)
    }

    #[test]
    fn fresh_verification_uses_one_focus_snapshot() {
        for (overview, focused, expected) in [
            (false, true, Some("foot")),
            (true, true, None),
            (false, false, None),
        ] {
            let dir = TempDir::new();
            let mut events = initial(vec![window(1, "foot", "private", focused)]);
            events[2] = json!({"OverviewOpenedOrClosed": {"is_open": overview}});
            let socket = fake_niri(&dir, events, vec![]);
            let context = NiriWindowTracker::query_focused_window_at(&socket, false).unwrap();
            assert_eq!(context.as_ref().and_then(|c| c.app_id.as_deref()), expected);
            assert!(context.as_ref().is_none_or(|c| c.title.is_none()));
        }
    }

    #[test]
    fn keyboard_layouts_follow_changes_and_switches() {
        let dir = TempDir::new();
        let mut events = initial(vec![]);
        events.insert(
            2,
            json!({"KeyboardLayoutsChanged": {"keyboard_layouts": {
                "names": ["English (US)", "German"], "current_idx": 0}}}),
        );
        let socket = fake_niri(
            &dir,
            events,
            vec![
                json!({"KeyboardLayoutSwitched": {"idx": 1}}),
                // Outside the known names: invalid until niri resends.
                json!({"KeyboardLayoutSwitched": {"idx": 5}}),
                json!({"KeyboardLayoutsChanged": {"keyboard_layouts": {
                    "names": ["French"], "current_idx": 0}}}),
            ],
        );
        let mut layouts =
            NiriKeyboardLayoutEvents::subscribe_at(&socket, Duration::from_secs(2)).unwrap();
        let expect = |names: &[&str], current_idx| NiriKeyboardLayouts {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            current_idx,
        };
        assert_eq!(
            layouts.layouts(),
            Some(&expect(&["English (US)", "German"], 0))
        );
        let deadline = || Instant::now() + Duration::from_secs(2);
        assert!(layouts.next(deadline()).unwrap());
        assert_eq!(
            layouts.layouts(),
            Some(&expect(&["English (US)", "German"], 1))
        );
        assert!(layouts.next(deadline()).unwrap());
        assert_eq!(layouts.layouts(), None);
        assert!(layouts.next(deadline()).unwrap());
        assert_eq!(layouts.layouts(), Some(&expect(&["French"], 0)));
    }

    #[test]
    fn unusable_keyboard_layouts_are_rejected() {
        for body in [
            json!({"names": [], "current_idx": 0}),
            json!({"names": ["English (US)"], "current_idx": 1}),
            json!({"names": [""], "current_idx": 0}),
            json!({"names": ["English (US)", 3], "current_idx": 0}),
            json!({"names": ["English (US)"]}),
        ] {
            assert_eq!(parse_keyboard_layouts(&body), None, "{body}");
        }
        // A switch with no known names stays unknown.
        let mut layouts = None;
        apply_layout_event(&mut layouts, &json!({"KeyboardLayoutSwitched": {"idx": 0}})).unwrap();
        assert_eq!(layouts, None);
    }

    #[test]
    fn unknown_well_formed_events_are_still_tolerated() {
        let mut state = State::default();
        state
            .apply(&json!({"SomeFutureEvent": {"anything": [1, 2]}}), false)
            .unwrap();
    }

    #[test]
    fn incomplete_or_ambiguous_snapshots_never_authorize_a_window() {
        let mut state = State::default();
        state
            .apply(
                &json!({"WindowsChanged": {"windows": [
                    window(1, "foot", "", true), window(2, "firefox", "", true)
                ]}}),
                false,
            )
            .unwrap();
        assert_eq!(state.focused(), Focused::nothing());
        assert!(state
            .apply(&json!({"ConfigLoaded": {"failed": false}}), false)
            .is_err());
        assert!(state
            .apply(&json!({"OverviewOpenedOrClosed": {}}), false)
            .is_err());
    }

    #[test]
    fn malformed_windows_never_authorize_another_one() {
        let without = |key: &str| {
            let mut record = window(2, "firefox", "secret", false);
            record.as_object_mut().unwrap().remove(key);
            record
        };
        let with = |key: &str, value: Value| {
            let mut record = window(2, "firefox", "secret", false);
            record[key] = value;
            record
        };
        for bad in [
            without("id"),
            with("id", json!("2")),
            without("is_focused"),
            with("is_focused", json!(null)),
            with("is_focused", json!("true")),
            with("app_id", json!(7)),
            with("title", json!([])),
            json!(null),
            // The same ID as the focused window.
            window(1, "firefox", "secret", false),
        ] {
            let dir = TempDir::new();
            let events = initial(vec![window(1, "foot", "", true), bad.clone()]);
            let socket = fake_niri(&dir, events, vec![]);
            let error = NiriWindowTracker::query_focused_window_at(&socket, false)
                .expect_err(&bad.to_string())
                .to_string();
            assert!(!error.contains("secret") && !error.contains("firefox"));
        }
        // niri reports null for a window without an app ID or title.
        let mut state = State::default();
        let unnamed = json!({"id": 3, "app_id": null, "title": null, "is_focused": true});
        state
            .apply(&json!({"WindowsChanged": {"windows": [unnamed]}}), false)
            .unwrap();
        assert_eq!(state.focused().context.and_then(|c| c.app_id), None);
    }

    #[test]
    fn a_malformed_later_event_loses_the_tracker_instead_of_keeping_focus() {
        for bad in [
            json!({"WindowFocusChanged": {}}),
            json!({"WindowFocusChanged": {"id": "2"}}),
            json!({"WindowClosed": {}}),
            json!({"WindowOpenedOrChanged": {"window": {"id": 1, "app_id": "foot"}}}),
            // Two variants in one event, even if each would be valid alone.
            json!({"WindowFocusChanged": {"id": 1}, "WindowClosed": {"id": 1}}),
            json!({}),
        ] {
            let dir = TempDir::new();
            let events = initial(vec![window(1, "foot", "", true)]);
            let socket = fake_niri(&dir, events, vec![bad.clone()]);
            let mut tracker = NiriWindowTracker::connect(&socket, None, false).unwrap();
            assert_eq!(app(next(&mut tracker)).as_deref(), Some("foot"));
            let error = tracker
                .next_window_timeout(Duration::from_secs(2))
                .expect_err(&bad.to_string());
            assert!(error.retryable);
        }
    }

    #[test]
    fn reports_the_initial_window_then_focus_changes() {
        let dir = TempDir::new();
        let socket = fake_niri(
            &dir,
            initial(vec![
                window(1, "firefox", "secret", true),
                window(2, "foot", "shell", false),
            ]),
            vec![json!({"WindowFocusChanged": {"id": 2}})],
        );
        let mut tracker = NiriWindowTracker::connect(&socket, None, false).unwrap();
        let first = next(&mut tracker).unwrap().unwrap();
        assert_eq!(first.app_id.as_deref(), Some("firefox"));
        assert_eq!(first.instance_id.as_deref(), Some("1"));
        assert_eq!(first.title, None, "titles are kept only on request");
        assert_eq!(
            tracker.identity_source(),
            WindowIdentitySource::DesktopFileName
        );
        assert_eq!(app(next(&mut tracker)).as_deref(), Some("foot"));
    }

    #[test]
    fn layer_focus_overview_and_closing_fail_closed() {
        let dir = TempDir::new();
        let socket = fake_niri(
            &dir,
            initial(vec![window(1, "firefox", "", true)]),
            vec![
                // A layer-shell surface took keyboard focus.
                json!({"WindowFocusChanged": {"id": null}}),
                json!({"WindowFocusChanged": {"id": 1}}),
                json!({"OverviewOpenedOrClosed": {"is_open": true}}),
                json!({"OverviewOpenedOrClosed": {"is_open": false}}),
                json!({"WindowClosed": {"id": 1}}),
            ],
        );
        let mut tracker = NiriWindowTracker::connect(&socket, None, false).unwrap();
        assert_eq!(app(next(&mut tracker)).as_deref(), Some("firefox"));
        assert_eq!(next(&mut tracker), Some(None), "layer focus");
        assert_eq!(app(next(&mut tracker)).as_deref(), Some("firefox"));
        assert_eq!(next(&mut tracker), Some(None), "overview");
        assert_eq!(app(next(&mut tracker)).as_deref(), Some("firefox"));
        assert_eq!(next(&mut tracker), Some(None), "closed");
    }

    #[test]
    fn a_new_focused_window_and_title_changes() {
        let dir = TempDir::new();
        let socket = fake_niri(
            &dir,
            initial(vec![window(1, "firefox", "one", true)]),
            vec![
                json!({"WindowOpenedOrChanged": {"window": window(1, "firefox", "two", true)}}),
                json!({"WindowOpenedOrChanged": {"window": window(7, "kitty", "", true)}}),
                json!({"SomeFutureEvent": {"x": 1}}),
            ],
        );
        let mut tracker = NiriWindowTracker::connect(&socket, None, true).unwrap();
        let first = next(&mut tracker).unwrap().unwrap();
        assert_eq!(first.title.as_deref(), Some("one"));
        let renamed = next(&mut tracker).unwrap().unwrap();
        assert_eq!(renamed.title.as_deref(), Some("two"));
        assert_eq!(app(next(&mut tracker)).as_deref(), Some("kitty"));
        assert_eq!(
            tracker
                .next_window_timeout(Duration::from_millis(200))
                .unwrap(),
            None,
            "unknown events are ignored"
        );
    }

    #[test]
    fn an_initially_unfocused_session_reports_no_window() {
        let dir = TempDir::new();
        let socket = fake_niri(&dir, initial(vec![window(1, "foot", "", false)]), vec![]);
        let mut tracker = NiriWindowTracker::connect(&socket, None, false).unwrap();
        assert_eq!(next(&mut tracker), Some(None));
    }

    #[test]
    fn a_closed_socket_is_a_retryable_disconnect() {
        let dir = TempDir::new();
        let socket = dir.path().join("niri.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            stream
                .write_all(line(json!({"Ok": "Handled"})).as_bytes())
                .unwrap();
            for event in initial(vec![]) {
                stream.write_all(line(event).as_bytes()).unwrap();
            }
        });
        let mut tracker = NiriWindowTracker::connect(&socket, None, false).unwrap();
        assert_eq!(next(&mut tracker), Some(None));
        let error = tracker
            .next_window_timeout(Duration::from_secs(2))
            .unwrap_err();
        assert!(error.retryable);
    }

    #[test]
    fn replies_are_unwrapped_and_errors_never_echo_text() {
        assert_eq!(
            response(br#"{"Ok":{"Version":"26.4.0"}}"#, "Version").unwrap(),
            json!("26.4.0")
        );
        assert_eq!(
            response(br#"{"Ok":"Handled"}"#, "Handled").unwrap(),
            Value::Null
        );
        let refused = response(br#"{"Err":"window firefox secret"}"#, "FocusedWindow")
            .unwrap_err()
            .to_string();
        assert!(!refused.contains("firefox") && !refused.contains("secret"));
        assert!(response(br#"{"Ok":{"Windows":[]}}"#, "Version").is_err());
    }

    #[test]
    fn a_missing_socket_variable_names_the_session() {
        let error = IpcWindowError::NotInSession(SOCKET_ENV, "niri").to_string();
        assert!(error.contains("NIRI_SOCKET"));
    }
}
