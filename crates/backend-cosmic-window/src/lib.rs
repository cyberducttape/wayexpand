//! Focused-window tracker for COSMIC (`cosmic-comp`).
//!
//! COSMIC publishes its windows over Wayland, not over a compositor IPC
//! socket: `ext_foreign_toplevel_list_v1` lists every toplevel with its app
//! ID, title and a stable identifier, and COSMIC's own
//! `zcosmic_toplevel_info_v1` (version 2 or later) adds each toplevel's
//! state, including `activated`. The focused window is the one toplevel
//! whose state is activated. COSMIC does not report whether a popup or
//! launcher above that toplevel owns keyboard focus, so a unique activated
//! toplevel is not sufficient evidence for app-scoped expansion. Until the
//! compositor exposes focused-surface identity, this tracker withholds the
//! application ID and title, so app-filtered snippets fail closed.
//!
//! It still reports the activated toplevel's opaque, stable identifier as
//! the window's instance ID. That carries no application identity, but it
//! changes whenever the activated window does, which is what lets the
//! daemon stop an expansion in flight when focus moves and lets the final
//! check before non-atomic output see a different window.
//!
//! The tracker follows the same contract as the other bridges: an initial
//! snapshot on connect, then one update per focus change. Titles are kept
//! only when the caller asks for them, and no title or app ID ever appears
//! in an error message.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use thiserror::Error;
use wayexpand_core::{WindowContext, WindowIdentitySource, WindowTracker, WindowTrackerError};
use wayland_client::protocol::{wl_callback, wl_registry};
use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as ext_handle, ext_foreign_toplevel_list_v1 as ext_list,
};

/// Client bindings for COSMIC's toplevel-info protocol, generated from the
/// vendored XML in `protocols/`.
#[allow(
    missing_docs,
    non_upper_case_globals,
    non_snake_case,
    unused_imports,
    clippy::all
)]
pub mod protocol {
    /// COSMIC workspaces. Generated only because toplevel-info's deprecated
    /// workspace events name this interface; WayExpand never binds it.
    pub mod workspace {
        use wayland_client;
        use wayland_client::protocol::*;

        pub mod __interfaces {
            use wayland_client::backend as wayland_backend;
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/cosmic-workspace-unstable-v1.xml");
        }
        use self::__interfaces::*;

        wayland_scanner::generate_client_code!("protocols/cosmic-workspace-unstable-v1.xml");
    }

    use self::workspace::*;
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::ext::foreign_toplevel_list::v1::client::*;
    use wayland_protocols::ext::workspace::v1::client::*;

    pub mod __interfaces {
        use super::workspace::__interfaces::*;
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::ext::foreign_toplevel_list::v1::client::__interfaces::*;
        use wayland_protocols::ext::workspace::v1::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cosmic-toplevel-info-unstable-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("protocols/cosmic-toplevel-info-unstable-v1.xml");
}

use protocol::{
    zcosmic_toplevel_handle_v1 as cosmic_handle, zcosmic_toplevel_info_v1 as cosmic_info,
};

pub const BACKEND_NAME: &str = "COSMIC toplevel info";

/// Bound on connecting and reading the initial window list.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// Bound on the fresh snapshot taken right before non-atomic output.
/// cosmic-comp refreshes toplevel state at most every 150 ms, and a new
/// client's handles report state only at the next refresh, so a complete
/// snapshot takes up to about 150 ms plus connection setup.
const VERIFY_TIMEOUT: Duration = Duration::from_millis(400);
/// `get_cosmic_toplevel`, which attaches state to an ext toplevel, arrived
/// in version 2. Version 3 only adds ext-workspace events.
const MIN_INFO_VERSION: u32 = 2;
const MAX_INFO_VERSION: u32 = 3;
const INFO_INTERFACE: &str = "zcosmic_toplevel_info_v1";
const LIST_INTERFACE: &str = "ext_foreign_toplevel_list_v1";
/// `zcosmic_toplevel_handle_v1.state` value for the focused toplevel.
const STATE_ACTIVATED: u32 = 2;

#[derive(Debug, Error)]
pub enum CosmicWindowError {
    #[error("could not connect to the Wayland compositor: {0}")]
    Connect(String),
    #[error("the compositor does not offer {0}; this does not look like a COSMIC session")]
    MissingGlobal(&'static str),
    #[error("Wayland protocol error: {0}")]
    Protocol(String),
    #[error("timed out waiting for the compositor")]
    Timeout,
    #[error("cancelled")]
    Cancelled,
}

#[derive(Default)]
struct Toplevel {
    identifier: Option<String>,
    app_id: Option<String>,
    title: Option<String>,
    pending_identifier: Option<String>,
    pending_app_id: Option<String>,
    pending_title: Option<String>,
    activated: bool,
    /// cosmic-comp sends a new COSMIC handle's first `state` on its next
    /// refresh, not in reply to the request; until then `activated` is
    /// unknown.
    state_known: bool,
    /// Version 2 and later of the info protocol batches updates across all
    /// toplevels and terminates the batch with the info object's `done`
    /// event. Keep the received value staged until that atomic boundary.
    pending_activated: Option<bool>,
    cosmic: Option<cosmic_handle::ZcosmicToplevelHandleV1>,
}

#[derive(Default)]
struct State {
    globals: Vec<(u32, String, u32)>,
    include_titles: bool,
    /// Registry names of the two globals this tracker depends on.
    bound: Vec<u32>,
    /// Keyed by protocol object ID, unique among live objects of this
    /// connection; entries are removed when their toplevel closes.
    toplevels: HashMap<u32, Toplevel>,
    cosmic_owner: HashMap<u32, u32>,
    info: Option<cosmic_info::ZcosmicToplevelInfoV1>,
    synced: bool,
    /// The compositor withdrew a global this tracker uses, or ended a list.
    lost: Option<&'static str>,
}

/// What currently holds focus, as reported to the engine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Focused {
    context: Option<WindowContext>,
    identity: WindowIdentitySource,
}

impl State {
    fn states_known(&self) -> bool {
        self.toplevels.values().all(|toplevel| toplevel.state_known)
    }

    fn focused(&self, _include_titles: bool) -> Focused {
        let mut active = self
            .toplevels
            .values()
            .filter(|toplevel| toplevel.activated);
        let (Some(toplevel), None) = (active.next(), active.next()) else {
            // Nothing activated (a panel, launcher or the desktop), or an
            // ambiguous answer: report no window so filters fail closed.
            return Focused::default();
        };
        // An activated toplevel can remain active under the launcher, app
        // library or a panel popup while that surface receives keyboard
        // input. Do not authorize app-scoped matching from this weaker
        // signal: report no app ID or title. The opaque identifier still
        // tells focus changes apart, so in-flight output stops on one.
        let Some(identifier) = toplevel
            .identifier
            .as_deref()
            .filter(|value| !value.is_empty())
        else {
            return Focused {
                context: None,
                identity: WindowIdentitySource::ToplevelMayNotOwnKeyboardFocus,
            };
        };
        Focused {
            context: Some(WindowContext {
                app_id: None,
                title: None,
                instance_id: Some(identifier.to_owned()),
            }),
            identity: WindowIdentitySource::ToplevelMayNotOwnKeyboardFocus,
        }
    }
}

/// `state` events carry an array of native-endian `u32` values.
fn is_activated(raw: &[u8]) -> bool {
    raw.chunks_exact(4)
        .filter_map(|chunk| chunk.try_into().ok())
        .any(|chunk| u32::from_ne_bytes(chunk) == STATE_ACTIVATED)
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
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => state.globals.push((name, interface, version)),
            wl_registry::Event::GlobalRemove { name } => {
                if state.bound.contains(&name) {
                    state.lost = Some("the compositor withdrew its toplevel interfaces");
                }
                state.globals.retain(|(global, _, _)| *global != name);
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
        if let wl_callback::Event::Done { .. } = event {
            state.synced = true;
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
        qh: &QueueHandle<Self>,
    ) {
        match event {
            ext_list::Event::Toplevel { toplevel } => {
                let mut entry = Toplevel::default();
                if let Some(info) = state.info.as_ref() {
                    let cosmic = info.get_cosmic_toplevel(&toplevel, qh, ());
                    state
                        .cosmic_owner
                        .insert(cosmic.id().protocol_id(), toplevel.id().protocol_id());
                    entry.cosmic = Some(cosmic);
                }
                state.toplevels.insert(toplevel.id().protocol_id(), entry);
            }
            ext_list::Event::Finished => {
                state.lost = Some("the compositor ended the toplevel list");
            }
            _ => {}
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
            ext_handle::Event::Closed => {
                if let Some(toplevel) = state.toplevels.remove(&id) {
                    if let Some(cosmic) = toplevel.cosmic {
                        state.cosmic_owner.remove(&cosmic.id().protocol_id());
                        cosmic.destroy();
                    }
                }
                handle.destroy();
            }
            ext_handle::Event::Title { title } => {
                if state.include_titles {
                    if let Some(toplevel) = state.toplevels.get_mut(&id) {
                        toplevel.pending_title = Some(title);
                    }
                }
            }
            ext_handle::Event::AppId { app_id } => {
                if let Some(toplevel) = state.toplevels.get_mut(&id) {
                    toplevel.pending_app_id = Some(app_id);
                }
            }
            ext_handle::Event::Identifier { identifier } => {
                if let Some(toplevel) = state.toplevels.get_mut(&id) {
                    toplevel.pending_identifier = Some(identifier);
                }
            }
            ext_handle::Event::Done => {
                if let Some(toplevel) = state.toplevels.get_mut(&id) {
                    if let Some(identifier) = toplevel.pending_identifier.take() {
                        toplevel.identifier = Some(identifier);
                    }
                    if let Some(app_id) = toplevel.pending_app_id.take() {
                        toplevel.app_id = Some(app_id);
                    }
                    if let Some(title) = toplevel.pending_title.take() {
                        toplevel.title = Some(title);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<cosmic_info::ZcosmicToplevelInfoV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &cosmic_info::ZcosmicToplevelInfoV1,
        event: cosmic_info::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            cosmic_info::Event::Done => {
                for toplevel in state.toplevels.values_mut() {
                    if let Some(activated) = toplevel.pending_activated.take() {
                        toplevel.activated = activated;
                        toplevel.state_known = true;
                    }
                }
            }
            cosmic_info::Event::Finished => {
                state.lost = Some("the compositor stopped sending toplevel state");
            }
            _ => {}
        }
    }

    // Only sent below version 2, which this tracker never binds; declared so
    // that an unexpected event cannot abort the connection.
    event_created_child!(State, cosmic_info::ZcosmicToplevelInfoV1, [
        cosmic_info::EVT_TOPLEVEL_OPCODE => (cosmic_handle::ZcosmicToplevelHandleV1, ()),
    ]);
}

impl Dispatch<cosmic_handle::ZcosmicToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &cosmic_handle::ZcosmicToplevelHandleV1,
        event: cosmic_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let cosmic_handle::Event::State { state: raw } = event {
            let owner = state.cosmic_owner.get(&handle.id().protocol_id()).copied();
            if let Some(toplevel) = owner.and_then(|owner| state.toplevels.get_mut(&owner)) {
                toplevel.pending_activated = Some(is_activated(&raw));
            }
        }
    }
}

fn protocol_error(error: impl std::fmt::Display) -> CosmicWindowError {
    CosmicWindowError::Protocol(error.to_string())
}

fn check_cancelled(cancelled: Option<&AtomicBool>) -> Result<(), CosmicWindowError> {
    if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        Err(CosmicWindowError::Cancelled)
    } else {
        Ok(())
    }
}

/// Dispatch what is queued, then wait until `deadline` for one more batch
/// of events and dispatch it. Returns `Ok` on a plain timeout.
fn pump(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
) -> Result<(), CosmicWindowError> {
    queue.dispatch_pending(state).map_err(protocol_error)?;
    connection.flush().map_err(protocol_error)?;
    let Some(guard) = queue.prepare_read() else {
        // Events arrived between dispatch and prepare; the caller loops.
        return Ok(());
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Ok(());
    }
    let timeout = rustix::event::Timespec {
        tv_sec: remaining.as_secs().try_into().unwrap_or(i64::MAX),
        tv_nsec: remaining.subsec_nanos().into(),
    };
    let fd = guard.connection_fd();
    let mut fds = [rustix::event::PollFd::new(
        &fd,
        rustix::event::PollFlags::IN
            | rustix::event::PollFlags::ERR
            | rustix::event::PollFlags::HUP,
    )];
    let ready = match rustix::event::poll(&mut fds, Some(&timeout)) {
        Err(rustix::io::Errno::INTR) => return Ok(()),
        result => result.map_err(protocol_error)?,
    };
    if ready == 0 {
        return Ok(());
    }
    let revents = fds[0].revents();
    if revents.intersects(rustix::event::PollFlags::ERR | rustix::event::PollFlags::HUP)
        && !revents.contains(rustix::event::PollFlags::IN)
    {
        return Err(CosmicWindowError::Protocol(
            "the Wayland connection closed".into(),
        ));
    }
    guard.read().map_err(protocol_error)?;
    queue.dispatch_pending(state).map_err(protocol_error)?;
    Ok(())
}

/// Wait until the compositor has answered every request sent so far.
fn roundtrip(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
    cancelled: Option<&AtomicBool>,
) -> Result<(), CosmicWindowError> {
    state.synced = false;
    connection.display().sync(&queue.handle(), ());
    while !state.synced {
        check_cancelled(cancelled)?;
        if Instant::now() >= deadline {
            return Err(CosmicWindowError::Timeout);
        }
        pump(connection, queue, state, deadline)?;
    }
    Ok(())
}

pub struct CosmicWindowTracker {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    include_titles: bool,
    current: Focused,
    pending: Option<Option<WindowContext>>,
}

impl CosmicWindowTracker {
    /// A bounded, side-effect-free check that the compositor offers COSMIC's
    /// toplevel state alongside the ext toplevel list.
    pub fn probe() -> Result<(), CosmicWindowError> {
        Self::connect(None, false, Instant::now() + REQUEST_TIMEOUT).map(drop)
    }

    /// Fresh focused-window snapshot for the final safety check immediately
    /// before non-atomic output. The short deadline keeps compositor trouble
    /// from holding the output path.
    pub fn query_focused_window(
        include_titles: bool,
    ) -> Result<Option<WindowContext>, CosmicWindowError> {
        Self::connect(None, include_titles, Instant::now() + VERIFY_TIMEOUT)
            .map(|tracker| tracker.current.context)
    }

    pub fn new() -> Result<Self, CosmicWindowError> {
        Self::new_cancellable_with_titles(None, false)
    }

    /// Titles are kept only when the configuration has a `title_contains`
    /// filter; app-ID matching needs none.
    pub fn new_with_titles(include_titles: bool) -> Result<Self, CosmicWindowError> {
        Self::new_cancellable_with_titles(None, include_titles)
    }

    pub fn new_cancellable_with_titles(
        cancelled: Option<&AtomicBool>,
        include_titles: bool,
    ) -> Result<Self, CosmicWindowError> {
        let mut tracker =
            Self::connect(cancelled, include_titles, Instant::now() + REQUEST_TIMEOUT)?;
        tracker.pending = Some(tracker.current.context.clone());
        Ok(tracker)
    }

    fn connect(
        cancelled: Option<&AtomicBool>,
        include_titles: bool,
        deadline: Instant,
    ) -> Result<Self, CosmicWindowError> {
        check_cancelled(cancelled)?;
        let connection = Connection::connect_to_env()
            .map_err(|error| CosmicWindowError::Connect(error.to_string()))?;
        let mut queue = connection.new_event_queue();
        let qh = queue.handle();
        let mut state = State {
            include_titles,
            ..State::default()
        };
        let registry = connection.display().get_registry(&qh, ());
        roundtrip(&connection, &mut queue, &mut state, deadline, cancelled)?;

        let find = |interface: &str| {
            state
                .globals
                .iter()
                .find(|(_, name, _)| name == interface)
                .map(|(name, _, version)| (*name, *version))
        };
        let (info_name, info_version) = find(INFO_INTERFACE)
            .filter(|(_, version)| *version >= MIN_INFO_VERSION)
            .ok_or(CosmicWindowError::MissingGlobal(INFO_INTERFACE))?;
        let (list_name, _) =
            find(LIST_INTERFACE).ok_or(CosmicWindowError::MissingGlobal(LIST_INTERFACE))?;

        // Bind the state interface first: each toplevel announced by the
        // list is attached to it as soon as it arrives.
        state.info = Some(registry.bind::<cosmic_info::ZcosmicToplevelInfoV1, _, _>(
            info_name,
            info_version.min(MAX_INFO_VERSION),
            &qh,
            (),
        ));
        registry.bind::<ext_list::ExtForeignToplevelListV1, _, _>(list_name, 1, &qh, ());
        state.bound = vec![info_name, list_name];
        // The roundtrip delivers the toplevels and sends a COSMIC handle
        // request for each. Their state follows on the compositor's next
        // refresh, so a snapshot is complete only once every toplevel has
        // reported it; a deadline that passes first fails the snapshot.
        roundtrip(&connection, &mut queue, &mut state, deadline, cancelled)?;
        while !state.states_known() {
            check_cancelled(cancelled)?;
            if let Some(reason) = state.lost {
                return Err(CosmicWindowError::Protocol(reason.into()));
            }
            if Instant::now() >= deadline {
                return Err(CosmicWindowError::Timeout);
            }
            pump(&connection, &mut queue, &mut state, deadline)?;
        }
        if let Some(reason) = state.lost {
            return Err(CosmicWindowError::Protocol(reason.into()));
        }

        let current = state.focused(include_titles);
        Ok(Self {
            connection,
            queue,
            state,
            include_titles,
            current,
            pending: None,
        })
    }

    /// Record the current focus and return it if it differs from what was
    /// last reported.
    fn refresh(&mut self) -> Option<Option<WindowContext>> {
        let next = self.state.focused(self.include_titles);
        if next == self.current {
            return None;
        }
        self.current = next;
        Some(self.current.context.clone())
    }
}

fn lost(message: impl Into<String>) -> WindowTrackerError {
    WindowTrackerError {
        backend: BACKEND_NAME,
        message: message.into(),
        retryable: true,
    }
}

impl WindowTracker for CosmicWindowTracker {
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
            pump(&self.connection, &mut self.queue, &mut self.state, deadline)
                .map_err(|error| lost(error.to_string()))?;
            if let Some(reason) = self.state.lost {
                return Err(lost(reason));
            }
            if let Some(update) = self.refresh() {
                return Ok(Some(update));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_ne_bytes())
            .collect()
    }

    fn toplevel(app_id: &str, title: &str, identifier: &str, activated: bool) -> Toplevel {
        Toplevel {
            identifier: Some(identifier.into()),
            app_id: Some(app_id.into()),
            title: Some(title.into()),
            pending_identifier: None,
            pending_app_id: None,
            pending_title: None,
            activated,
            state_known: true,
            pending_activated: None,
            cosmic: None,
        }
    }

    fn state_with(toplevels: Vec<Toplevel>) -> State {
        let mut state = State::default();
        for (id, toplevel) in (1..).zip(toplevels) {
            state.toplevels.insert(id, toplevel);
        }
        state
    }

    #[test]
    fn a_snapshot_is_complete_only_when_every_state_has_arrived() {
        let mut state = state_with(vec![toplevel("firefox", "", "a", true)]);
        assert!(state.states_known());
        state.toplevels.insert(9, Toplevel::default());
        assert!(
            !state.states_known(),
            "a new handle's state is still pending"
        );
    }

    #[test]
    fn activated_state_is_read_from_the_state_array() {
        assert!(is_activated(&states(&[0, STATE_ACTIVATED])));
        assert!(!is_activated(&states(&[0, 1, 3])));
        assert!(!is_activated(&[]));
        // A truncated trailing value is ignored, not misread.
        assert!(!is_activated(&[2, 0]));
    }

    #[test]
    fn activated_toplevel_is_not_authorized_as_keyboard_target() {
        let state = state_with(vec![
            toplevel("org.gnome.TextEditor", "notes", "a", false),
            toplevel("firefox", "secret page", "b", true),
        ]);
        let focused = state.focused(false);
        let context = focused.context.clone().expect("the window is identified");
        assert_eq!(context.app_id, None, "no app identity is authorized");
        assert_eq!(context.title, None);
        assert_eq!(context.instance_id.as_deref(), Some("b"));
        assert_eq!(
            focused.identity,
            WindowIdentitySource::ToplevelMayNotOwnKeyboardFocus
        );
        assert_eq!(
            state.focused(true),
            focused,
            "requesting titles cannot establish keyboard-target identity"
        );
    }

    #[test]
    fn a_focus_move_between_windows_is_still_a_change() {
        // Without the opaque identifier every focused window would look
        // alike, and the daemon could not stop output when focus moves.
        let first = state_with(vec![
            toplevel("kitty", "shell", "a", true),
            toplevel("firefox", "page", "b", false),
        ])
        .focused(false);
        let second = state_with(vec![
            toplevel("kitty", "shell", "a", false),
            toplevel("firefox", "page", "b", true),
        ])
        .focused(false);
        assert_ne!(first, second);
        assert_ne!(
            first.context.and_then(|context| context.instance_id),
            second.context.and_then(|context| context.instance_id)
        );
    }

    #[test]
    fn no_or_ambiguous_activation_reports_no_window() {
        let none = state_with(vec![toplevel("firefox", "", "a", false)]);
        assert_eq!(none.focused(false), Focused::default());
        let two = state_with(vec![
            toplevel("firefox", "", "a", true),
            toplevel("kitty", "", "b", true),
        ]);
        assert_eq!(two.focused(false), Focused::default());
    }

    #[test]
    fn errors_never_contain_window_identity() {
        for error in [
            CosmicWindowError::MissingGlobal(INFO_INTERFACE),
            CosmicWindowError::Timeout,
            CosmicWindowError::Protocol("the Wayland connection closed".into()),
        ] {
            let text = error.to_string();
            assert!(!text.contains("firefox"));
        }
    }
}
