//! Focused-window tracker over `wlr-foreign-toplevel-management-unstable-v1`.
//!
//! Used on wlroots compositors that publish focus only through this
//! protocol, such as labwc. Each toplevel handle reports its app ID, title
//! and state; changes become current at the handle's `done` event. The
//! focused window is the one toplevel whose committed state includes
//! `activated`. When none is (the desktop has focus) or more than one is,
//! nothing is reported, so `app_filter` snippets fail closed.
//!
//! The protocol has no window identifier that is stable across client
//! connections. Each handle therefore gets an instance ID that is unique
//! within this process and never reused, so focus moving between two
//! windows of one application is still a change. Such IDs cannot be
//! compared with a snapshot from another connection, so there is no fresh
//! check before non-atomic output: as on KDE and GNOME, focus changes are
//! seen through the event stream, and a reconnect, which renumbers every
//! window, counts as a change. Compositors may also keep a
//! window activated while a layer-shell surface (a launcher) or their own
//! menus hold keyboard focus; which ones do is recorded per desktop in the
//! support matrix.
//!
//! The tracker follows the same contract as the other bridges: an initial
//! snapshot on connect, then one update per focus change. Titles are kept
//! only when the caller asks for them, and no title or app ID ever appears
//! in an error message.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use thiserror::Error;
use wayexpand_core::{WindowContext, WindowIdentitySource, WindowTracker, WindowTrackerError};
use wayland_client::protocol::{wl_callback, wl_registry};
use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as handle, zwlr_foreign_toplevel_manager_v1 as manager,
};

pub const BACKEND_NAME: &str = "wlr foreign toplevel";

/// Bound on connecting and reading the initial window list.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const MANAGER_INTERFACE: &str = "zwlr_foreign_toplevel_manager_v1";
/// Version 3 adds only the `parent` event, which the tracker ignores.
const MAX_MANAGER_VERSION: u32 = 3;
/// `zwlr_foreign_toplevel_handle_v1.state` value for the focused toplevel.
const STATE_ACTIVATED: u32 = 2;

/// Source of instance IDs; shared by every tracker in the process so that
/// no two handles, even across reconnects, are ever given the same ID.
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

fn next_instance() -> String {
    format!("wlr-{}", NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed))
}

#[derive(Debug, Error)]
pub enum ToplevelWindowError {
    #[error("could not connect to the Wayland compositor: {0}")]
    Connect(String),
    #[error("the compositor does not offer {0}")]
    MissingGlobal(&'static str),
    #[error("Wayland protocol error: {0}")]
    Protocol(String),
    #[error("timed out waiting for the compositor")]
    Timeout,
    #[error("cancelled")]
    Cancelled,
}

/// Properties of one toplevel, as last committed by `done`, plus the
/// changes received since.
#[derive(Default)]
struct Toplevel {
    /// Process-unique; see the module documentation.
    instance: String,
    app_id: Option<String>,
    title: Option<String>,
    activated: bool,
    pending_app_id: Option<String>,
    pending_title: Option<String>,
    pending_activated: Option<bool>,
    /// The handle has sent its first `done`; until then it is incomplete.
    committed: bool,
}

impl Toplevel {
    fn commit(&mut self) {
        if let Some(app_id) = self.pending_app_id.take() {
            self.app_id = Some(app_id);
        }
        if let Some(title) = self.pending_title.take() {
            self.title = Some(title);
        }
        if let Some(activated) = self.pending_activated.take() {
            self.activated = activated;
        }
        self.committed = true;
    }
}

#[derive(Default)]
struct State {
    globals: Vec<(u32, String, u32)>,
    manager_name: Option<u32>,
    /// Keyed by protocol object ID, unique among live objects of this
    /// connection; entries are removed when their toplevel closes.
    toplevels: HashMap<u32, Toplevel>,
    synced: bool,
    /// The compositor withdrew the manager or stopped sending toplevels.
    lost: Option<&'static str>,
}

/// What currently holds focus, as reported to the engine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Focused {
    context: Option<WindowContext>,
    identity: WindowIdentitySource,
}

impl State {
    fn complete(&self) -> bool {
        self.toplevels.values().all(|toplevel| toplevel.committed)
    }

    fn focused(&self, include_titles: bool) -> Focused {
        let mut active = self
            .toplevels
            .values()
            .filter(|toplevel| toplevel.committed && toplevel.activated);
        let (Some(toplevel), None) = (active.next(), active.next()) else {
            // Nothing activated (the desktop), or an ambiguous answer:
            // report no window so filters fail closed.
            return Focused::default();
        };
        let app_id = toplevel
            .app_id
            .as_deref()
            .filter(|value| !value.trim().is_empty());
        let title = include_titles
            .then_some(toplevel.title.as_deref())
            .flatten()
            .filter(|value| !value.is_empty());
        if app_id.is_none() && title.is_none() {
            return Focused::default();
        }
        Focused {
            context: Some(WindowContext {
                app_id: app_id.map(str::to_owned),
                title: title.map(str::to_owned),
                instance_id: Some(toplevel.instance.clone()),
            }),
            identity: if app_id.is_some() {
                WindowIdentitySource::DesktopFileName
            } else {
                WindowIdentitySource::Unavailable
            },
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
                if state.manager_name == Some(name) {
                    state.lost = Some("the compositor withdrew its toplevel manager");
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

impl Dispatch<manager::ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &manager::ZwlrForeignToplevelManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            manager::Event::Toplevel { toplevel } => {
                state.toplevels.insert(
                    toplevel.id().protocol_id(),
                    Toplevel {
                        instance: next_instance(),
                        ..Toplevel::default()
                    },
                );
            }
            manager::Event::Finished => {
                state.lost = Some("the compositor stopped sending toplevels");
            }
            _ => {}
        }
    }

    event_created_child!(State, manager::ZwlrForeignToplevelManagerV1, [
        manager::EVT_TOPLEVEL_OPCODE => (handle::ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<handle::ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &handle::ZwlrForeignToplevelHandleV1,
        event: handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = proxy.id().protocol_id();
        if let handle::Event::Closed = event {
            state.toplevels.remove(&id);
            proxy.destroy();
            return;
        }
        let Some(toplevel) = state.toplevels.get_mut(&id) else {
            return;
        };
        match event {
            handle::Event::Title { title } => toplevel.pending_title = Some(title),
            handle::Event::AppId { app_id } => toplevel.pending_app_id = Some(app_id),
            handle::Event::State { state: raw } => {
                toplevel.pending_activated = Some(is_activated(&raw));
            }
            handle::Event::Done => toplevel.commit(),
            _ => {}
        }
    }
}

fn protocol_error(error: impl std::fmt::Display) -> ToplevelWindowError {
    ToplevelWindowError::Protocol(error.to_string())
}

fn check_cancelled(cancelled: Option<&AtomicBool>) -> Result<(), ToplevelWindowError> {
    if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        Err(ToplevelWindowError::Cancelled)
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
) -> Result<(), ToplevelWindowError> {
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
        return Err(ToplevelWindowError::Protocol(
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
) -> Result<(), ToplevelWindowError> {
    state.synced = false;
    connection.display().sync(&queue.handle(), ());
    while !state.synced {
        check_cancelled(cancelled)?;
        if Instant::now() >= deadline {
            return Err(ToplevelWindowError::Timeout);
        }
        pump(connection, queue, state, deadline)?;
    }
    Ok(())
}

pub struct ToplevelWindowTracker {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    include_titles: bool,
    current: Focused,
    pending: Option<Option<WindowContext>>,
}

impl ToplevelWindowTracker {
    /// A bounded, side-effect-free check that the compositor offers the
    /// toplevel manager and answers with a complete window list.
    pub fn probe() -> Result<(), ToplevelWindowError> {
        Self::connect(None, false, Instant::now() + REQUEST_TIMEOUT).map(drop)
    }

    pub fn new() -> Result<Self, ToplevelWindowError> {
        Self::new_cancellable_with_titles(None, false)
    }

    pub fn new_cancellable(cancelled: Option<&AtomicBool>) -> Result<Self, ToplevelWindowError> {
        Self::new_cancellable_with_titles(cancelled, false)
    }

    /// Titles are kept only when the configuration has a `title_contains`
    /// filter; app-ID matching needs none.
    pub fn new_with_titles(include_titles: bool) -> Result<Self, ToplevelWindowError> {
        Self::new_cancellable_with_titles(None, include_titles)
    }

    pub fn new_cancellable_with_titles(
        cancelled: Option<&AtomicBool>,
        include_titles: bool,
    ) -> Result<Self, ToplevelWindowError> {
        let mut tracker =
            Self::connect(cancelled, include_titles, Instant::now() + REQUEST_TIMEOUT)?;
        tracker.pending = Some(tracker.current.context.clone());
        Ok(tracker)
    }

    fn connect(
        cancelled: Option<&AtomicBool>,
        include_titles: bool,
        deadline: Instant,
    ) -> Result<Self, ToplevelWindowError> {
        check_cancelled(cancelled)?;
        let connection = Connection::connect_to_env()
            .map_err(|error| ToplevelWindowError::Connect(error.to_string()))?;
        let mut queue = connection.new_event_queue();
        let qh = queue.handle();
        let mut state = State::default();
        let registry = connection.display().get_registry(&qh, ());
        roundtrip(&connection, &mut queue, &mut state, deadline, cancelled)?;

        let (name, version) = state
            .globals
            .iter()
            .find(|(_, interface, _)| interface == MANAGER_INTERFACE)
            .map(|(name, _, version)| (*name, *version))
            .ok_or(ToplevelWindowError::MissingGlobal(MANAGER_INTERFACE))?;
        registry.bind::<manager::ZwlrForeignToplevelManagerV1, _, _>(
            name,
            version.min(MAX_MANAGER_VERSION),
            &qh,
            (),
        );
        state.manager_name = Some(name);
        // wlroots announces every existing toplevel, each followed by its
        // properties and `done`, in reply to the bind. Wait for every
        // announced handle's first `done` in case a compositor spreads them.
        roundtrip(&connection, &mut queue, &mut state, deadline, cancelled)?;
        while !state.complete() {
            check_cancelled(cancelled)?;
            if let Some(reason) = state.lost {
                return Err(ToplevelWindowError::Protocol(reason.into()));
            }
            if Instant::now() >= deadline {
                return Err(ToplevelWindowError::Timeout);
            }
            pump(&connection, &mut queue, &mut state, deadline)?;
        }
        if let Some(reason) = state.lost {
            return Err(ToplevelWindowError::Protocol(reason.into()));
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

impl WindowTracker for ToplevelWindowTracker {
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

    fn committed(app_id: &str, title: &str, activated: bool) -> Toplevel {
        let mut toplevel = Toplevel {
            instance: next_instance(),
            pending_app_id: Some(app_id.into()),
            pending_title: Some(title.into()),
            pending_activated: Some(activated),
            ..Toplevel::default()
        };
        toplevel.commit();
        toplevel
    }

    fn state_with(toplevels: Vec<Toplevel>) -> State {
        let mut state = State::default();
        for (id, toplevel) in (1..).zip(toplevels) {
            state.toplevels.insert(id, toplevel);
        }
        state
    }

    #[test]
    fn activated_state_is_read_from_the_state_array() {
        assert!(is_activated(&states(&[0, STATE_ACTIVATED])));
        assert!(!is_activated(&states(&[0, 1, 3])));
        assert!(!is_activated(&[]));
        assert!(!is_activated(&[2, 0]), "a truncated value is ignored");
    }

    #[test]
    fn changes_apply_only_at_done() {
        let mut toplevel = committed("foot", "a", false);
        toplevel.pending_activated = Some(true);
        toplevel.pending_app_id = Some("kitty".into());
        let mut state = state_with(vec![toplevel]);
        assert_eq!(
            state.focused(false),
            Focused::default(),
            "uncommitted activation does not count"
        );
        state.toplevels.get_mut(&1).unwrap().commit();
        let context = state.focused(false).context.unwrap();
        assert_eq!(context.app_id.as_deref(), Some("kitty"));
    }

    #[test]
    fn the_single_activated_toplevel_is_focused_with_its_instance_id() {
        let state = state_with(vec![
            committed("org.gnome.TextEditor", "notes", false),
            committed("firefox", "secret page", true),
        ]);
        let focused = state.focused(false);
        let context = focused.context.expect("one window is activated");
        assert_eq!(context.app_id.as_deref(), Some("firefox"));
        let instance = context.instance_id.expect("an exact instance");
        assert!(instance.starts_with("wlr-"));
        assert_eq!(context.title, None, "titles are kept only on request");
        assert_eq!(focused.identity, WindowIdentitySource::DesktopFileName);
        assert_eq!(
            state.focused(true).context.unwrap().title.as_deref(),
            Some("secret page")
        );
    }

    #[test]
    fn no_ambiguous_or_incomplete_activation_reports_no_window() {
        let none = state_with(vec![committed("firefox", "", false)]);
        assert_eq!(none.focused(false), Focused::default());
        let two = state_with(vec![
            committed("firefox", "", true),
            committed("kitty", "", true),
        ]);
        assert_eq!(two.focused(false), Focused::default());
        let mut incomplete = state_with(vec![committed("firefox", "", true)]);
        assert!(incomplete.complete());
        incomplete.toplevels.insert(9, Toplevel::default());
        assert!(!incomplete.complete(), "a new handle has not sent done");
    }

    #[test]
    fn windows_of_one_application_have_distinct_instance_ids() {
        let mut state = state_with(vec![
            committed("foot", "", true),
            committed("foot", "", false),
        ]);
        let first = state.focused(false);
        state.toplevels.get_mut(&1).unwrap().activated = false;
        state.toplevels.get_mut(&2).unwrap().activated = true;
        let second = state.focused(false);
        assert_ne!(first, second, "a focus move within one app is a change");
        assert_eq!(
            first.context.unwrap().app_id,
            second.context.unwrap().app_id
        );
    }

    #[test]
    fn errors_never_contain_window_identity() {
        for error in [
            ToplevelWindowError::MissingGlobal(MANAGER_INTERFACE),
            ToplevelWindowError::Timeout,
            ToplevelWindowError::Protocol("the Wayland connection closed".into()),
        ] {
            assert!(!error.to_string().contains("firefox"));
        }
    }
}
