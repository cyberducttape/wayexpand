//! Focused-window tracking for GNOME (Mutter).
//!
//! Mutter exposes no Wayland protocol or public D-Bus API for the focused
//! window: `org.gnome.Shell.Introspect` answers only allowlisted callers,
//! and `org.gnome.Shell.Eval` is disabled outside unsafe mode. The bridge is
//! WayExpand's own GNOME Shell extension
//! (`gnome-extension/wayexpand-window-tracker@cyberducttape.github.io`),
//! which runs inside GNOME Shell. A tracker calls its `Subscribe()` method
//! and receives the current window in the reply; the extension then calls
//! `WindowChanged` on this process's private bus connection for each focus
//! or title change. Calls are accepted only from the process that owns
//! `org.gnome.Shell`, so another local client cannot forge window identity.

use sha2::{Digest, Sha256};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use thiserror::Error;
use wayexpand_core::{
    window_update_channel, WindowContext, WindowTracker, WindowTrackerError, WindowUpdateReceiver,
    WindowUpdateSender,
};
use zbus::{blocking::Connection, interface, zvariant::OwnedValue};

const BACKEND_NAME: &str = "gnome-window";
const SHELL_NAME: &str = "org.gnome.Shell";
const TRACKER_PATH: &str = "/org/wayexpand/ShellWindowTracker";
const TRACKER_IFACE: &str = "org.wayexpand.ShellWindowTracker1";
/// GNOME Shell has served `org.gnome.Shell.Extensions` at both object paths
/// across supported releases (GNOME 50 serves it only at `/org/gnome/Shell`).
/// Try them in this order, the same order as `scripts/gnome-extension-dbus.sh`.
const EXTENSIONS_PATHS: [&str; 2] = ["/org/gnome/Shell/Extensions", "/org/gnome/Shell"];
const EXTENSIONS_IFACE: &str = "org.gnome.Shell.Extensions";
/// The extension protocol this tracker speaks.
const PROTOCOL_VERSION: u32 = 2;
const INPUT_SOURCE_CONTROL_VERSION: u32 = 1;
const KEYBOARD_LAYOUT_VERSION: u32 = 2;
const DBUS_CONNECTION_TIMEOUT: Duration = Duration::from_secs(3);
const DBUS_METHOD_TIMEOUT: Duration = Duration::from_secs(1);
const DBUS_INPUT_SOURCE_METHOD_TIMEOUT: Duration = Duration::from_secs(12);
const TRACKER_HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(1);
/// GNOME Shell answers D-Bus on its main thread, which can stall under load;
/// tolerate unanswered checks this long before treating the tracker as lost.
/// A definite "no such object" (extension disabled) ends it at once.
const TRACKER_HEALTH_GRACE: Duration = Duration::from_secs(10);

/// The extension's UUID (also its directory name).
pub const EXTENSION_UUID: &str = "wayexpand-window-tracker@cyberducttape.github.io";
const EXTENSION_METADATA: &str = include_str!(
    "../../../gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/metadata.json"
);
const EXTENSION_SCRIPT: &str = include_str!(
    "../../../gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/extension.js"
);
const EXTENSION_NOTIFICATION_QUEUE: &str = include_str!(
    "../../../gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/notification-queue.js"
);
const EXTENSION_KEYBOARD_COMPAT: &str = include_str!(
    "../../../gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/keyboard-compat.js"
);

/// The extension's files as `(file name, contents)`, so any installation
/// method can install the exact bundled version.
pub fn extension_files() -> [(&'static str, &'static str); 4] {
    [
        ("metadata.json", EXTENSION_METADATA),
        ("extension.js", EXTENSION_SCRIPT),
        ("notification-queue.js", EXTENSION_NOTIFICATION_QUEUE),
        ("keyboard-compat.js", EXTENSION_KEYBOARD_COMPAT),
    ]
}

#[derive(Debug, Error)]
pub enum GnomeWindowError {
    #[error("D-Bus call failed: {0}")]
    DBus(#[from] zbus::Error),
    #[error("session D-Bus connection setup exceeded its time limit")]
    ConnectionTimedOut,
    #[error("GNOME Shell is not running on the session bus")]
    ShellNotRunning,
    #[error("the WayExpand GNOME Shell extension is not enabled (run `wayexpand setup`)")]
    ExtensionNotActive,
    #[error("the WayExpand GNOME Shell extension speaks protocol {0}; this WayExpand needs {PROTOCOL_VERSION}")]
    ProtocolMismatch(u32),
    #[error("the loaded WayExpand GNOME Shell extension does not expose a build identity; log out and back in to load the installed version")]
    BuildIdentityUnavailable,
    #[error("the loaded WayExpand GNOME Shell extension build does not match this WayExpand installation (loaded {0}); log out and back in")]
    BuildIdentityMismatch(String),
    #[error("GNOME Shell input-source control is unavailable; update or enable the WayExpand GNOME Shell extension")]
    InputSourceControlUnavailable,
    #[error("GNOME Shell did not provide the active XKB keyboard model and options")]
    KeyboardLayoutUnavailable,
    #[error("the WayExpand GNOME Shell extension speaks keyboard-layout protocol {0}; this WayExpand needs {KEYBOARD_LAYOUT_VERSION}")]
    KeyboardLayoutProtocolMismatch(u32),
    #[error("the WayExpand GNOME Shell extension speaks input-source protocol {0}; this WayExpand needs {INPUT_SOURCE_CONTROL_VERSION}")]
    InputSourceControlProtocolMismatch(u32),
    #[error("GNOME Shell did not activate the requested input source")]
    InputSourceActivationFailed,
    /// The loaded extension predates the input-source switch protocol, so
    /// Shell could not honour a deadline or leave a user's switch alone.
    #[error("the loaded WayExpand GNOME Shell extension is too old to switch input sources safely (it cannot enforce a deadline); log out and back in to load the installed version, then try again")]
    InputSourceSwitchProtocolOutdated,
    /// The loaded extension speaks a newer switch protocol than this
    /// WayExpand: logging in again does not help, updating WayExpand does.
    #[error("the loaded WayExpand GNOME Shell extension speaks input-source switch protocol {0}, newer than this WayExpand ({INPUT_SOURCE_SWITCH_PROTOCOL}); update WayExpand so it matches the extension")]
    InputSourceSwitchProtocolNewer(u32),
    /// The extension was reloaded, re-enabled or replaced (without GNOME
    /// Shell restarting) since it was verified.
    #[error("the WayExpand GNOME Shell extension was reloaded or replaced since setup checked it; nothing was activated. Run setup again")]
    ExtensionReloaded,
    /// GNOME has not registered the source yet, or its IBus connection or
    /// engine is not ready. Usually transient: trying again can succeed.
    #[error("GNOME Shell has not made the requested input source available yet ({0})")]
    InputSourceUnavailable(String),
    /// GNOME activated the source, then switched to another one, typically
    /// because a source-list change or IBus becoming ready reloaded its
    /// input-source manager. The source GNOME ended on is named.
    #[error(
        "GNOME Shell switched to {0}:{1} after activating the requested input source; try again"
    )]
    InputSourceActivationReverted(String, String),
    /// Another source became active during confirmation that is not the
    /// one GNOME's reload would restore: someone chose it, so it is left
    /// alone rather than overridden.
    #[error("the input source changed to {0}:{1} while WayExpand was activating another one; it was left as chosen")]
    InputSourceChangedDuringActivation(String, String),
    /// GNOME Shell handled the request only after the deadline WayExpand
    /// gave it (its main loop was busy), and so did not activate anything.
    #[error("GNOME Shell was too busy to switch the input source in time and changed nothing; try again")]
    InputSourceActivationExpired,
    /// The activation time budget ran out before GNOME showed the requested
    /// source for every confirming read.
    #[error("GNOME Shell did not keep the requested input source active long enough to confirm it; try again")]
    InputSourceActivationUnconfirmed,
    /// A conditional activation needs the extension to vouch for user
    /// switches, and right now it cannot: activating could override a
    /// switch the user just made, so nothing was activated.
    #[error("the WayExpand GNOME Shell extension cannot confirm right now that the input source was not switched by hand; nothing was activated")]
    UserSwitchesUnverifiable,
    #[error("GNOME Shell restarted; the window tracker reconnects")]
    ShellRestarted,
    #[error("window tracking setup was cancelled")]
    Cancelled,
}

impl GnomeWindowError {
    /// Whether establishing the session-bus connection itself failed.
    /// Failures after connecting, including a missing Shell owner, are not
    /// evidence that the session bus is unavailable.
    pub fn is_session_bus_unavailable(&self) -> bool {
        matches!(self, Self::ConnectionTimedOut)
            || matches!(
                self,
                Self::DBus(
                    zbus::Error::Address(_)
                        | zbus::Error::InputOutput(_)
                        | zbus::Error::Handshake(_)
                        | zbus::Error::Connection(_, _)
                )
            )
    }
}

struct WindowTrackerService {
    sender: Mutex<WindowUpdateSender>,
    /// Session-bus methods are callable by any local client; accept focus
    /// reports only from the process that owned org.gnome.Shell at setup.
    shell_owner: String,
}

fn is_shell_sender(sender: Option<&str>, shell_owner: &str) -> bool {
    sender == Some(shell_owner)
}

fn window_context(app_id: String, title: String, instance_id: String) -> Option<WindowContext> {
    // A client-chosen app ID must not claim a reserved process identity.
    let app_id = if wayexpand_core::is_reserved_process_app_id(&app_id) {
        String::new()
    } else {
        app_id
    };
    if app_id.is_empty() && title.is_empty() && instance_id.is_empty() {
        // Shell UI (overview, a menu) has focus, or no window does.
        None
    } else {
        Some(WindowContext {
            app_id: (!app_id.is_empty()).then_some(app_id),
            title: (!title.is_empty()).then_some(title),
            instance_id: (!instance_id.is_empty()).then(|| format!("mutter:{instance_id}")),
        })
    }
}

#[interface(name = "org.wayexpand.WindowTracker1")]
impl WindowTrackerService {
    fn window_changed(
        &self,
        app_id: String,
        title: String,
        instance_id: String,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) {
        if !is_shell_sender(
            header.sender().map(|sender| sender.as_str()),
            &self.shell_owner,
        ) {
            return;
        }
        // A dropped receiver or poisoned lock means nobody is listening any
        // more; this callback must never panic on the D-Bus dispatcher.
        if let Ok(sender) = self.sender.lock() {
            let _ = sender.send(window_context(app_id, title, instance_id));
        }
    }
}

/// Build a session-bus connection without letting authentication or socket
/// setup strand the caller.
fn bounded_session_connection(
    builder: zbus::connection::Builder<'_>,
    timeout: Duration,
) -> Result<Connection, GnomeWindowError> {
    let connect = async move {
        builder
            .build()
            .await
            .map(Connection::from)
            .map_err(GnomeWindowError::DBus)
    };
    let timeout = async {
        async_io::Timer::after(timeout).await;
        Err(GnomeWindowError::ConnectionTimedOut)
    };
    futures_lite::future::block_on(futures_lite::future::race(connect, timeout))
}

fn plain_connection() -> Result<Connection, GnomeWindowError> {
    plain_connection_with_method_timeout(DBUS_METHOD_TIMEOUT)
}

fn plain_connection_with_method_timeout(
    method_timeout: Duration,
) -> Result<Connection, GnomeWindowError> {
    bounded_session_connection(
        zbus::connection::Builder::session()?.method_timeout(method_timeout),
        DBUS_CONNECTION_TIMEOUT,
    )
}

fn shell_owner(connection: &Connection) -> Result<String, GnomeWindowError> {
    connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &(SHELL_NAME,),
        )
        .and_then(|reply| reply.body().deserialize::<String>())
        .map_err(|_| GnomeWindowError::ShellNotRunning)
}

fn input_source_control_version(
    connection: &Connection,
    owner: &str,
) -> Result<u32, GnomeWindowError> {
    let reply = connection.call_method(
        Some(owner),
        TRACKER_PATH,
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &(TRACKER_IFACE, "InputSourceControlVersion"),
    );
    let version = match reply {
        Ok(reply) => {
            if reply.header().sender().map(|name| name.as_str()) != Some(owner) {
                return Err(GnomeWindowError::ShellRestarted);
            }
            reply
                .body()
                .deserialize::<OwnedValue>()
                .ok()
                .and_then(|value| u32::try_from(value).ok())
        }
        Err(error) if is_missing_object(&error) => {
            return Err(GnomeWindowError::InputSourceControlUnavailable)
        }
        Err(error) => return Err(GnomeWindowError::DBus(error)),
    };
    match version {
        Some(INPUT_SOURCE_CONTROL_VERSION) => Ok(INPUT_SOURCE_CONTROL_VERSION),
        Some(other) => Err(GnomeWindowError::InputSourceControlProtocolMismatch(other)),
        None => Err(GnomeWindowError::InputSourceControlUnavailable),
    }
}

/// Read the active source from GNOME Shell's live InputSourceManager. The
/// deprecated gsettings `current` key is deliberately not consulted.
pub fn active_input_source() -> Result<(String, String), GnomeWindowError> {
    let connection = plain_connection()?;
    let owner = shell_owner(&connection)?;
    input_source_control_version(&connection, &owner)?;
    read_active_input_source(&connection, &owner)
}

/// Read GNOME Shell's live keyboard source and the model/options its active
/// InputSourceManager settings object applies. An IBus source is returned as
/// such so callers fail closed rather than substituting stale settings.
pub fn active_keyboard_layout() -> Result<KeyboardLayout, GnomeWindowError> {
    read_active_keyboard_layout(&plain_connection()?)
}

/// GNOME's active source kind and ID, its XKB layout ID, model and options.
pub type KeyboardLayout = (String, String, String, String, Vec<String>);

/// Reads the active keyboard layout repeatedly over one session-bus
/// connection. Opening a connection authenticates and starts a bus thread,
/// which a poller would otherwise repeat on every read. Each read still
/// resolves the Shell's owner, checks the protocol version and that replies
/// come from that owner; after any failure the connection is dropped and the
/// next read opens a fresh one.
#[derive(Default)]
pub struct KeyboardLayoutReader {
    connection: Option<Connection>,
}

impl KeyboardLayoutReader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read(&mut self) -> Result<KeyboardLayout, GnomeWindowError> {
        let connection = match self.connection.take() {
            Some(connection) => connection,
            None => plain_connection()?,
        };
        let layout = read_active_keyboard_layout(&connection)?;
        self.connection = Some(connection);
        Ok(layout)
    }
}

fn read_active_keyboard_layout(
    connection: &Connection,
) -> Result<KeyboardLayout, GnomeWindowError> {
    let owner = shell_owner(connection)?;
    let reply = connection.call_method(
        Some(owner.as_str()),
        TRACKER_PATH,
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &(TRACKER_IFACE, "KeyboardLayoutVersion"),
    )?;
    if reply.header().sender().map(|name| name.as_str()) != Some(owner.as_str()) {
        return Err(GnomeWindowError::ShellRestarted);
    }
    let version = reply
        .body()
        .deserialize::<OwnedValue>()
        .ok()
        .and_then(|value| u32::try_from(value).ok());
    match version {
        Some(KEYBOARD_LAYOUT_VERSION) => {}
        Some(other) => return Err(GnomeWindowError::KeyboardLayoutProtocolMismatch(other)),
        None => return Err(GnomeWindowError::KeyboardLayoutUnavailable),
    }
    let reply = connection.call_method(
        Some(owner.as_str()),
        TRACKER_PATH,
        Some(TRACKER_IFACE),
        "GetActiveKeyboardLayout",
        &(),
    )?;
    if reply.header().sender().map(|name| name.as_str()) != Some(owner.as_str()) {
        return Err(GnomeWindowError::ShellRestarted);
    }
    Ok(reply
        .body()
        .deserialize::<(String, String, String, String, Vec<String>)>()?)
}

/// Build identity reported by the currently loaded extension instance. GNOME
/// retains the extension metadata in memory across on-disk updates, so this
/// distinguishes the loaded code from newly installed files.
pub fn extension_build_identity() -> Result<String, GnomeWindowError> {
    let connection = plain_connection()?;
    let owner = shell_owner(&connection)?;
    read_build_identity(&connection, &owner)
}

fn read_build_identity(connection: &Connection, owner: &str) -> Result<String, GnomeWindowError> {
    let reply = connection.call_method(
        Some(owner),
        TRACKER_PATH,
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &(TRACKER_IFACE, "BuildIdentity"),
    );
    let identity = match reply {
        Ok(reply) => {
            if reply.header().sender().map(|name| name.as_str()) != Some(owner) {
                return Err(GnomeWindowError::ShellRestarted);
            }
            reply
                .body()
                .deserialize::<OwnedValue>()
                .ok()
                .and_then(|value| String::try_from(value).ok())
        }
        Err(error) if is_missing_object(&error) => {
            return Err(GnomeWindowError::BuildIdentityUnavailable)
        }
        Err(error) => return Err(GnomeWindowError::DBus(error)),
    };
    identity
        .filter(|identity| !identity.is_empty())
        .ok_or(GnomeWindowError::BuildIdentityUnavailable)
}

fn ensure_current_build_identity(
    connection: &Connection,
    owner: &str,
) -> Result<(), GnomeWindowError> {
    let identity = read_build_identity(connection, owner)?;
    let expected = bundled_extension_build_identity();
    if identity == expected {
        Ok(())
    } else {
        Err(GnomeWindowError::BuildIdentityMismatch(identity))
    }
}

/// SHA-256 identity of the bundled extension implementation modules. The
/// metadata carries the same identity for GNOME Shell to expose from its
/// loaded copy, so stale imported modules are covered as well as extension.js.
pub fn bundled_extension_build_identity() -> String {
    use std::fmt::Write as _;
    let mut digest = Sha256::new();
    for (name, contents) in extension_files()
        .into_iter()
        .filter(|(name, _)| *name != "metadata.json")
    {
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update(contents.as_bytes());
        digest.update([0xff]);
    }
    digest
        .finalize()
        .iter()
        .fold(String::from("sha256:"), |mut identity, byte| {
            let _ = write!(identity, "{byte:02x}");
            identity
        })
}

fn read_active_input_source(
    connection: &Connection,
    owner: &str,
) -> Result<(String, String), GnomeWindowError> {
    let reply = connection.call_method(
        Some(owner),
        TRACKER_PATH,
        Some(TRACKER_IFACE),
        "GetActiveInputSource",
        &(),
    )?;
    if reply.header().sender().map(|name| name.as_str()) != Some(owner) {
        return Err(GnomeWindowError::ShellRestarted);
    }
    reply
        .body()
        .deserialize::<(String, String)>()
        .map_err(GnomeWindowError::DBus)
}

/// Spacing of the read-backs that confirm an activation.
const ACTIVATION_CONFIRM_POLL: Duration = Duration::from_millis(100);
/// Consecutive read-backs that must show the requested source. An
/// asynchronous reload of GNOME's input-source manager (after a source-list
/// change, or when IBus becomes ready) can re-activate another source just
/// after the acknowledgement; one read is not enough to see that.
const ACTIVATION_STABLE_READS: u32 = 3;
/// How many times the activation is requested before a revert is reported.
const ACTIVATION_MAX_REQUESTS: u32 = 3;
/// A D-Bus call is not started with less time than this left in the budget.
const ACTIVATION_MIN_CALL: Duration = Duration::from_millis(100);

const INPUT_SOURCE_UNAVAILABLE_ERROR: &str =
    "org.wayexpand.ShellWindowTracker1.Error.InputSourceUnavailable";
/// The extension stopped retrying because the user switched sources; the
/// detail is exactly `<kind>:<id>` of the source the user chose.
const USER_SWITCHED_ERROR: &str = "org.wayexpand.ShellWindowTracker1.Error.UserSwitched";

/// Activate an input source through GNOME Shell's own InputSourceManager,
/// then confirm it by reading the active source back from that manager
/// until it holds.
///
/// One deadline, `DBUS_INPUT_SOURCE_METHOD_TIMEOUT` from the start, covers
/// the whole operation: finding the Shell, checking the extension, reading
/// the previous source, every request and every read-back. Each call gets a
/// connection bounded by the time left, and a result that arrives after the
/// deadline never counts, not even the last confirming read.
///
/// If the previously active source comes back, it is requested again (a
/// bounded number of times) only when the extension shows the user made no
/// switch meanwhile, so the change was GNOME's reload. A switch by the user,
/// or an extension that cannot tell, is never overridden. An extension
/// too old for the switch protocol is refused before anything is requested:
/// it could only activate unconditionally, with no deadline in Shell.
pub fn activate_input_source(kind: &str, id: &str) -> Result<(String, String), GnomeWindowError> {
    activate(None, kind, id, None)
}

/// For the GNOME e2e only: send one instance-fenced activation request
/// naming `instance`, with none of WayExpand's own checks first, so the
/// fence Shell itself enforces is what answers. Not for production use.
#[doc(hidden)]
pub fn request_activation_in_instance_for_test(
    kind: &str,
    id: &str,
    instance: &str,
) -> Result<(String, String), GnomeWindowError> {
    let connection = plain_connection()?;
    let owner = shell_owner(&connection)?;
    let deadline = shell_deadline_us(Instant::now() + Duration::from_secs(5));
    let reply = connection
        .call_method(
            Some(owner.as_str()),
            TRACKER_PATH,
            Some(TRACKER_IFACE),
            "ActivateInputSourceInInstance",
            &(kind, id, instance, deadline),
        )
        .map_err(activation_call_error)?;
    reply.body().deserialize().map_err(GnomeWindowError::DBus)
}

/// As [`activate_input_source`], but only through the Shell and extension
/// build that `context` verified: if GNOME Shell was replaced since, it
/// fails with [`GnomeWindowError::ShellRestarted`] before requesting
/// anything.
pub fn activate_input_source_in(
    context: &ActivationContext,
    kind: &str,
    id: &str,
) -> Result<(String, String), GnomeWindowError> {
    activate(Some(context), kind, id, None)
}

/// As [`activate_input_source_in`], but only while `expected_current` is the
/// active source. The user-switch counter is read before that source is
/// checked and every request carries it, so Shell itself refuses the
/// activation if the user switched at any moment after the check, not only
/// during confirmation. An extension that cannot vouch for user switches
/// gets no activation ([`GnomeWindowError::UserSwitchesUnverifiable`]).
pub fn activate_input_source_in_if_current(
    context: &ActivationContext,
    kind: &str,
    id: &str,
    expected_current: (&str, &str),
) -> Result<(String, String), GnomeWindowError> {
    activate(Some(context), kind, id, Some(expected_current))
}

fn activate(
    context: Option<&ActivationContext>,
    kind: &str,
    id: &str,
    expected_current: Option<(&str, &str)>,
) -> Result<(String, String), GnomeWindowError> {
    if !matches!(kind, "ibus" | "xkb") || id.is_empty() || id.len() > 256 {
        return Err(GnomeWindowError::InputSourceActivationFailed);
    }
    // Set before anything that can block. GNOME may need to refresh its
    // asynchronous IBus source registry before acknowledging activation, so
    // this user-requested operation gets a longer budget than diagnostics.
    let timing = ActivationTiming {
        deadline: Instant::now() + DBUS_INPUT_SOURCE_METHOD_TIMEOUT,
        poll: ACTIVATION_CONFIRM_POLL,
    };
    // The deadline Shell enforces is fixed here, once, from the same
    // deadline as ours: time spent connecting or waiting later never moves
    // it.
    let shell_deadline = shell_deadline_us(timing.deadline);
    let owner = timing.call(|remaining| shell_owner(&activation_connection(remaining)?))?;
    if context.is_some_and(|context| context.owner != owner) {
        return Err(GnomeWindowError::ShellRestarted);
    }
    timing.call(|remaining| {
        input_source_control_version(&activation_connection(remaining)?, &owner)
    })?;
    // Trust the switch protocol only when the extension says it speaks it;
    // never guess from which methods happen to exist. An extension without
    // it offers only an unconditional activation that Shell could perform
    // after WayExpand stopped waiting, so it is refused.
    timing.call(|remaining| {
        input_source_switch_protocol(&activation_connection(remaining)?, &owner)
    })?;
    // Through a verified context, the same extension build and loaded
    // instance must still be in place: GNOME Shell keeps its bus name when
    // only the extension is reloaded or replaced.
    if let Some(context) = context {
        let build = timing
            .call(|remaining| read_build_identity(&activation_connection(remaining)?, &owner))?;
        let instance = timing.call(|remaining| {
            read_extension_instance(&activation_connection(remaining)?, &owner)
        })?;
        if build != context.build_identity || instance != context.extension_instance {
            return Err(GnomeWindowError::ExtensionReloaded);
        }
    }
    // For a conditional activation, take the user-switch token first and
    // only then confirm the expected source: the token then predates the
    // check, and Shell refuses every request made with it once the user has
    // switched since.
    let mut fenced_token = match expected_current {
        Some(_) => Some(
            timing
                .call(|remaining| read_user_switches(&activation_connection(remaining)?, &owner))?
                .ok_or(GnomeWindowError::UserSwitchesUnverifiable)?,
        ),
        None => None,
    };
    let previous = timing
        .call(|remaining| read_active_input_source(&activation_connection(remaining)?, &owner))?;
    check_expected_current(&previous, expected_current)?;
    let requested = (kind.to_owned(), id.to_owned());
    confirm_activation(
        &requested,
        &previous,
        ActivationCalls {
            request: |remaining, expected: Option<&SwitchToken>| {
                let connection = activation_connection(remaining)?;
                // Through a verified context, every request names the
                // verified extension instance and Shell enforces it in the
                // same main-loop turn as each attempt: the token's instance
                // must be that one, and without a token the instance-fenced
                // method carries it. Nothing here relies on a read made
                // before the request.
                if let (Some(context), Some(token)) = (context, expected) {
                    if token.instance != context.extension_instance {
                        return Err(GnomeWindowError::ExtensionReloaded);
                    }
                }
                // With a switch token, Shell itself checks that the counter
                // instance and count are unchanged in the same main-loop
                // turn as the activation, so a switch made after our own
                // check, or a reloaded extension, is never undone.
                let reply = match expected {
                    Some(token) => connection
                        .call_method(
                            Some(owner.as_str()),
                            TRACKER_PATH,
                            Some(TRACKER_IFACE),
                            "ActivateInputSourceIfUnchanged",
                            &(
                                kind,
                                id,
                                token.instance.as_str(),
                                token.count,
                                shell_deadline,
                            ),
                        )
                        // The extension said it speaks the protocol; a
                        // missing method is a mismatch, never a reason to
                        // fall back to the unconditional activation.
                        .map_err(|error| {
                            if is_missing_object(&error) {
                                zbus::Error::Failure(
                                    "the extension lacks ActivateInputSourceIfUnchanged".into(),
                                )
                            } else {
                                error
                            }
                        }),
                    // Without a token, a verified context still fences the
                    // instance in Shell.
                    None if context.is_some() => connection
                        .call_method(
                            Some(owner.as_str()),
                            TRACKER_PATH,
                            Some(TRACKER_IFACE),
                            "ActivateInputSourceInInstance",
                            &(
                                kind,
                                id,
                                context
                                    .map(|context| context.extension_instance.as_str())
                                    .unwrap_or_default(),
                                shell_deadline,
                            ),
                        )
                        .map_err(|error| {
                            if is_missing_object(&error) {
                                zbus::Error::Failure(
                                    "the extension lacks ActivateInputSourceInInstance".into(),
                                )
                            } else {
                                error
                            }
                        }),
                    // Without a context there is no verified instance; the
                    // extension still takes a deadline.
                    None => connection.call_method(
                        Some(owner.as_str()),
                        TRACKER_PATH,
                        Some(TRACKER_IFACE),
                        "ActivateInputSourceBefore",
                        &(kind, id, shell_deadline),
                    ),
                }
                .map_err(activation_call_error)?;
                if reply.header().sender().map(|name| name.as_str()) != Some(owner.as_str()) {
                    return Err(GnomeWindowError::ShellRestarted);
                }
                reply.body().deserialize().map_err(GnomeWindowError::DBus)
            },
            observe: |remaining| {
                read_active_input_source(&activation_connection(remaining)?, &owner)
            },
            // The first read is the token taken before the expected-source
            // check, when there is one; later reads are fresh.
            user_switches: |remaining| match fenced_token.take() {
                Some(token) => Ok(Some(token)),
                None => read_user_switches(&activation_connection(remaining)?, &owner),
            },
        },
        timing,
    )
}

/// A conditional activation goes ahead only while the expected source is
/// still the active one; another source is the user's choice and is kept.
fn check_expected_current(
    active: &(String, String),
    expected_current: Option<(&str, &str)>,
) -> Result<(), GnomeWindowError> {
    match expected_current {
        Some((kind, id)) if (active.0.as_str(), active.1.as_str()) != (kind, id) => {
            Err(GnomeWindowError::InputSourceChangedDuringActivation(
                active.0.clone(),
                active.1.clone(),
            ))
        }
        _ => Ok(()),
    }
}

/// The GNOME Shell instance and extension build that were checked able to
/// switch input sources safely. Setup takes one before changing GNOME's
/// configuration, revalidates it immediately before each change, and
/// activates only through it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivationContext {
    owner: String,
    build_identity: String,
    /// The loaded extension instance (its switch-counter instance).
    extension_instance: String,
}

impl ActivationContext {
    /// Check, without changing anything, that the loaded extension can
    /// switch input sources safely: input-source control, the switch
    /// protocol, and a build identity.
    pub fn verify() -> Result<Self, GnomeWindowError> {
        let connection = plain_connection()?;
        let owner = shell_owner(&connection)?;
        input_source_control_version(&connection, &owner)?;
        input_source_switch_protocol(&connection, &owner)?;
        let build_identity = read_build_identity(&connection, &owner)?;
        let extension_instance = read_extension_instance(&connection, &owner)?;
        Ok(Self {
            owner,
            build_identity,
            extension_instance,
        })
    }

    /// Whether the same Shell and extension build are still in place and
    /// still able to switch sources: run immediately before a change.
    pub fn revalidate(&self) -> Result<(), GnomeWindowError> {
        let current = Self::verify()?;
        if current.owner != self.owner {
            return Err(GnomeWindowError::ShellRestarted);
        }
        if current.build_identity != self.build_identity
            || current.extension_instance != self.extension_instance
        {
            return Err(GnomeWindowError::ExtensionReloaded);
        }
        Ok(())
    }
}

/// A connection for one activation call. zbus fixes a connection's method
/// timeout when it is built, and connecting and the call run one after the
/// other, so `remaining` is split between them: see [`split_call_budget`].
fn activation_connection(remaining: Duration) -> Result<Connection, GnomeWindowError> {
    let (connect, method) = split_call_budget(remaining);
    bounded_session_connection(
        zbus::connection::Builder::session()?.method_timeout(method),
        connect,
    )
}

/// Split the time left for one call into a connection timeout and a method
/// timeout whose sum never exceeds it. Connecting to the session bus takes
/// milliseconds, so it gets at most a quarter (and at most
/// `DBUS_CONNECTION_TIMEOUT`); the call gets the rest.
fn split_call_budget(remaining: Duration) -> (Duration, Duration) {
    let connect = (remaining / 4).min(DBUS_CONNECTION_TIMEOUT);
    let method = remaining
        .saturating_sub(connect)
        .min(DBUS_INPUT_SOURCE_METHOD_TIMEOUT);
    (connect, method)
}

/// The extension's user-switch count together with the counter instance
/// that produced it. Counts of different instances (the extension was
/// disabled and enabled again) are never comparable.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SwitchToken {
    instance: String,
    count: u32,
}

/// The input-source switch protocol this WayExpand speaks.
const INPUT_SOURCE_SWITCH_PROTOCOL: u32 = 2;

/// Check that the extension speaks [`INPUT_SOURCE_SWITCH_PROTOCOL`]. An
/// extension without the property, or with an older version, is an older
/// build still loaded (log in again); a newer version needs a newer
/// WayExpand. Either way activation is refused.
fn input_source_switch_protocol(
    connection: &Connection,
    owner: &str,
) -> Result<(), GnomeWindowError> {
    let reply = match connection.call_method(
        Some(owner),
        TRACKER_PATH,
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &(TRACKER_IFACE, "InputSourceSwitchProtocol"),
    ) {
        Ok(reply) => reply,
        Err(error) if is_missing_object(&error) => {
            return Err(GnomeWindowError::InputSourceSwitchProtocolOutdated)
        }
        Err(error) => return Err(activation_call_error(error)),
    };
    if reply.header().sender().map(|name| name.as_str()) != Some(owner) {
        return Err(GnomeWindowError::ShellRestarted);
    }
    let version = reply
        .body()
        .deserialize::<OwnedValue>()
        .ok()
        .and_then(|value| u32::try_from(value).ok());
    switch_protocol_verdict(version)
}

fn switch_protocol_verdict(version: Option<u32>) -> Result<(), GnomeWindowError> {
    match version {
        Some(INPUT_SOURCE_SWITCH_PROTOCOL) => Ok(()),
        Some(newer) if newer > INPUT_SOURCE_SWITCH_PROTOCOL => {
            Err(GnomeWindowError::InputSourceSwitchProtocolNewer(newer))
        }
        _ => Err(GnomeWindowError::InputSourceSwitchProtocolOutdated),
    }
}

/// The user-switch token, or `None` when the extension cannot vouch for
/// every source right now.
fn read_user_switches(
    connection: &Connection,
    owner: &str,
) -> Result<Option<SwitchToken>, GnomeWindowError> {
    let reply = connection
        .call_method(
            Some(owner),
            TRACKER_PATH,
            Some(TRACKER_IFACE),
            "GetInputSourceUserSwitches",
            &(),
        )
        .map_err(GnomeWindowError::DBus)?;
    if reply.header().sender().map(|name| name.as_str()) != Some(owner) {
        return Err(GnomeWindowError::ShellRestarted);
    }
    let (available, instance, count) = reply
        .body()
        .deserialize::<(bool, String, u32)>()
        .map_err(GnomeWindowError::DBus)?;
    Ok(available.then_some(SwitchToken { instance, count }))
}

/// The extension's counter instance: new whenever the extension is
/// enabled again, so it identifies this loaded instance of it. Reported
/// whether or not the extension can vouch for user switches.
fn read_extension_instance(
    connection: &Connection,
    owner: &str,
) -> Result<String, GnomeWindowError> {
    let reply = connection
        .call_method(
            Some(owner),
            TRACKER_PATH,
            Some(TRACKER_IFACE),
            "GetInputSourceUserSwitches",
            &(),
        )
        .map_err(activation_call_error)?;
    if reply.header().sender().map(|name| name.as_str()) != Some(owner) {
        return Err(GnomeWindowError::ShellRestarted);
    }
    let (_, instance, _) = reply
        .body()
        .deserialize::<(bool, String, u32)>()
        .map_err(GnomeWindowError::DBus)?;
    Ok(instance)
}

/// The extension names a source it cannot activate yet (not registered, or
/// IBus not ready) with its own D-Bus error; keep that apart from failures.
fn activation_call_error(error: zbus::Error) -> GnomeWindowError {
    if let zbus::Error::MethodError(name, detail, _) = &error {
        match name.as_str() {
            INPUT_SOURCE_UNAVAILABLE_ERROR => {
                return GnomeWindowError::InputSourceUnavailable(detail.clone().unwrap_or_default())
            }
            USER_SWITCHED_ERROR => return user_switched_error(detail.as_deref()),
            ACTIVATION_EXPIRED_ERROR => return GnomeWindowError::InputSourceActivationExpired,
            INSTANCE_CHANGED_ERROR => return GnomeWindowError::ExtensionReloaded,
            // Requests go to the unique name of the Shell we verified; when
            // it is gone the bus says so and nothing else received them.
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner" => {
                return GnomeWindowError::ShellRestarted
            }
            _ => {}
        }
    }
    GnomeWindowError::DBus(error)
}

/// The user switched sources while the extension was still retrying: leave
/// their choice alone and name it. Kinds never contain `:`, ids may.
fn user_switched_error(detail: Option<&str>) -> GnomeWindowError {
    let (kind, id) = detail
        .and_then(|detail| detail.split_once(':'))
        .unwrap_or(("", ""));
    GnomeWindowError::InputSourceChangedDuringActivation(kind.to_owned(), id.to_owned())
}

/// The extension's answer to a conditional request that reached an
/// extension instance other than the one named: it activated nothing.
const INSTANCE_CHANGED_ERROR: &str = "org.wayexpand.ShellWindowTracker1.Error.InstanceChanged";

/// The extension's answer to a request it handled after its deadline: it
/// activated nothing.
const ACTIVATION_EXPIRED_ERROR: &str = "org.wayexpand.ShellWindowTracker1.Error.Expired";

/// Time kept between the deadline given to GNOME Shell and WayExpand's own,
/// for the reply to travel back: Shell stops trying this long before
/// WayExpand stops waiting, so it never acts after WayExpand gave up.
const SHELL_DEADLINE_MARGIN: Duration = Duration::from_millis(250);

/// The absolute `CLOCK_MONOTONIC` time, in microseconds, by which Shell must
/// have activated the source: [`SHELL_DEADLINE_MARGIN`] before `deadline`,
/// WayExpand's own. `Instant` reads `CLOCK_MONOTONIC` on Linux, and GLib's
/// `g_get_monotonic_time()` reads it too, so Shell compares the value
/// directly, however late its main loop handles the call. Computed once per
/// activation, never from a remaining budget captured earlier.
fn shell_deadline_us(deadline: Instant) -> i64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let now_us = now.tv_sec.saturating_mul(1_000_000) + now.tv_nsec / 1_000;
    let budget = deadline
        .saturating_duration_since(Instant::now())
        .saturating_sub(SHELL_DEADLINE_MARGIN);
    now_us.saturating_add(i64::try_from(budget.as_micros()).unwrap_or(i64::MAX))
}

#[derive(Clone, Copy)]
struct ActivationTiming {
    /// For the whole activation, every call included.
    deadline: Instant,
    poll: Duration,
}

impl ActivationTiming {
    /// Run one blocking call with the time left. It is not started with
    /// less than [`ACTIVATION_MIN_CALL`] left, and its result, success or
    /// failure, is replaced by `InputSourceActivationUnconfirmed` when it
    /// returns at or after the deadline.
    fn call<T>(
        &self,
        call: impl FnOnce(Duration) -> Result<T, GnomeWindowError>,
    ) -> Result<T, GnomeWindowError> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining < ACTIVATION_MIN_CALL {
            return Err(GnomeWindowError::InputSourceActivationUnconfirmed);
        }
        let result = call(remaining);
        if Instant::now() >= self.deadline {
            return Err(GnomeWindowError::InputSourceActivationUnconfirmed);
        }
        result
    }

    fn pause(&self) {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(self.poll.min(remaining));
    }
}

/// The blocking calls of an activation; each gets the time left and must
/// not take longer.
struct ActivationCalls<R, O, U> {
    request: R,
    observe: O,
    user_switches: U,
}

/// Request `requested` and confirm it through `observe`: it must read back
/// [`ACTIVATION_STABLE_READS`] times in a row, every read before the
/// deadline.
///
/// A read showing `previous`, the source active before the first request,
/// is requested again, up to [`ACTIVATION_MAX_REQUESTS`], only when the
/// user-switch count is unchanged since before the first request: the
/// change was GNOME's reload. A changed count means the user chose it and is
/// `InputSourceChangedDuringActivation`; a count the extension cannot give
/// stops at once with `InputSourceActivationReverted`, because a user's
/// switch must never be overridden. Any other source is the user's choice
/// too. Running out of time is `InputSourceActivationUnconfirmed`.
fn confirm_activation<R, O, U>(
    requested: &(String, String),
    previous: &(String, String),
    mut calls: ActivationCalls<R, O, U>,
    timing: ActivationTiming,
) -> Result<(String, String), GnomeWindowError>
where
    R: FnMut(Duration, Option<&SwitchToken>) -> Result<(String, String), GnomeWindowError>,
    O: FnMut(Duration) -> Result<(String, String), GnomeWindowError>,
    U: FnMut(Duration) -> Result<Option<SwitchToken>, GnomeWindowError>,
{
    let switches_before = timing.call(&mut calls.user_switches)?;
    let mut requests = 0;
    loop {
        // Every request, the first and each retry, carries the count taken
        // before the first one: a user switch at any point since then makes
        // Shell refuse it.
        let acknowledged =
            timing.call(|remaining| (calls.request)(remaining, switches_before.as_ref()))?;
        requests += 1;
        if &acknowledged != requested {
            return Err(GnomeWindowError::InputSourceActivationFailed);
        }
        let mut stable = 0;
        let observed = loop {
            let observed = timing.call(&mut calls.observe)?;
            if &observed != requested {
                break observed;
            }
            stable += 1;
            if stable >= ACTIVATION_STABLE_READS {
                return Ok(observed);
            }
            timing.pause();
        };
        if &observed != previous {
            return Err(GnomeWindowError::InputSourceChangedDuringActivation(
                observed.0, observed.1,
            ));
        }
        // The previous source is back: GNOME's reload, or the user
        // switching back to it.
        let switches_now = timing.call(&mut calls.user_switches)?;
        match (&switches_before, &switches_now) {
            (Some(before), Some(now)) if before == now => {}
            (Some(_), Some(_)) => {
                return Err(GnomeWindowError::InputSourceChangedDuringActivation(
                    observed.0, observed.1,
                ))
            }
            _ => {
                return Err(GnomeWindowError::InputSourceActivationReverted(
                    observed.0, observed.1,
                ))
            }
        }
        if requests >= ACTIVATION_MAX_REQUESTS {
            return Err(GnomeWindowError::InputSourceActivationReverted(
                observed.0, observed.1,
            ));
        }
        timing.pause();
    }
}

/// What a `Version` property read says about the extension.
#[derive(Debug)]
enum VersionAnswer {
    Version(u32),
    /// The object or interface does not exist: the extension is disabled.
    Missing,
    /// No usable answer (timeout, transient error).
    Unanswered(zbus::Error),
}

fn read_version(connection: &Connection) -> VersionAnswer {
    let reply = connection.call_method(
        Some(SHELL_NAME),
        TRACKER_PATH,
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &(TRACKER_IFACE, "Version"),
    );
    match reply {
        Ok(reply) => match reply
            .body()
            .deserialize::<OwnedValue>()
            .ok()
            .and_then(|value| u32::try_from(value).ok())
        {
            Some(version) => VersionAnswer::Version(version),
            None => VersionAnswer::Missing,
        },
        Err(error) if is_missing_object(&error) => VersionAnswer::Missing,
        Err(error) => VersionAnswer::Unanswered(error),
    }
}

fn is_missing_object(error: &zbus::Error) -> bool {
    match error {
        zbus::Error::MethodError(name, _, _) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.UnknownObject"
                | "org.freedesktop.DBus.Error.UnknownInterface"
                | "org.freedesktop.DBus.Error.UnknownMethod"
                | "org.freedesktop.DBus.Error.UnknownProperty"
                | "org.freedesktop.DBus.Error.InvalidArgs"
        ),
        _ => false,
    }
}

fn is_not_subscribed(error: &zbus::Error) -> bool {
    matches!(
        error,
        zbus::Error::MethodError(name, _, _)
            if name.as_str() == "org.freedesktop.DBus.Error.AccessDenied"
    )
}

/// A `WindowTracker` backed by the WayExpand GNOME Shell extension.
pub struct GnomeWindowTracker {
    /// Serves the callback interface the extension calls.
    connection: Connection,
    receiver: WindowUpdateReceiver,
    shell_owner: String,
    next_health_check: Instant,
    last_healthy: Instant,
}

impl GnomeWindowTracker {
    /// A side-effect-free check: GNOME Shell runs and the WayExpand
    /// extension answers with a compatible protocol version.
    pub fn probe() -> Result<(), GnomeWindowError> {
        let connection = plain_connection()?;
        let owner = shell_owner(&connection)?;
        match read_version(&connection) {
            VersionAnswer::Version(PROTOCOL_VERSION) => {
                ensure_current_build_identity(&connection, &owner)
            }
            VersionAnswer::Version(other) => Err(GnomeWindowError::ProtocolMismatch(other)),
            VersionAnswer::Missing => Err(GnomeWindowError::ExtensionNotActive),
            VersionAnswer::Unanswered(error) => Err(GnomeWindowError::DBus(error)),
        }
    }

    pub fn new() -> Result<Self, GnomeWindowError> {
        Self::new_cancellable(None)
    }

    /// Subscribe to the extension. `cancelled` lets a UI give up between the
    /// bounded setup steps.
    pub fn new_cancellable(cancelled: Option<&AtomicBool>) -> Result<Self, GnomeWindowError> {
        Self::new_cancellable_with_titles(cancelled, false)
    }

    /// Subscribe without window titles by default. `include_titles` is used
    /// only when the active snippet configuration has a `title_contains`
    /// filter; ordinary app-ID filtering needs no title metadata.
    pub fn new_with_titles(include_titles: bool) -> Result<Self, GnomeWindowError> {
        Self::new_cancellable_with_titles(None, include_titles)
    }

    pub fn new_cancellable_with_titles(
        cancelled: Option<&AtomicBool>,
        include_titles: bool,
    ) -> Result<Self, GnomeWindowError> {
        let check_cancelled = || {
            if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                Err(GnomeWindowError::Cancelled)
            } else {
                Ok(())
            }
        };
        check_cancelled()?;
        let shell_owner = shell_owner(&plain_connection()?)?;
        check_cancelled()?;
        let (sender, receiver) = window_update_channel();
        // Serve the callback before subscribing, so no update can arrive
        // before the interface exists.
        let connection = bounded_session_connection(
            zbus::connection::Builder::session()?
                .method_timeout(DBUS_METHOD_TIMEOUT)
                .serve_at(
                    "/WindowTracker",
                    WindowTrackerService {
                        sender: Mutex::new(sender.clone()),
                        shell_owner: shell_owner.clone(),
                    },
                )?,
            DBUS_CONNECTION_TIMEOUT,
        )?;
        check_cancelled()?;
        match read_version(&connection) {
            VersionAnswer::Version(PROTOCOL_VERSION) => {
                ensure_current_build_identity(&connection, &shell_owner)?;
            }
            VersionAnswer::Version(other) => return Err(GnomeWindowError::ProtocolMismatch(other)),
            VersionAnswer::Missing => return Err(GnomeWindowError::ExtensionNotActive),
            VersionAnswer::Unanswered(error) => return Err(GnomeWindowError::DBus(error)),
        }
        let reply = if include_titles {
            connection.call_method(
                Some(SHELL_NAME),
                TRACKER_PATH,
                Some(TRACKER_IFACE),
                "SubscribeWithTitles",
                &(true,),
            )?
        } else {
            connection.call_method(
                Some(SHELL_NAME),
                TRACKER_PATH,
                Some(TRACKER_IFACE),
                "Subscribe",
                &(),
            )?
        };
        // The reply comes from whoever owns org.gnome.Shell now; if that
        // changed since setup began, start over rather than trust it.
        if reply.header().sender().map(|name| name.as_str()) != Some(shell_owner.as_str()) {
            return Err(GnomeWindowError::ShellRestarted);
        }
        let (app_id, title, instance_id): (String, String, String) = reply.body().deserialize()?;
        let _ = sender.send(window_context(app_id, title, instance_id));
        Ok(Self {
            connection,
            receiver,
            shell_owner,
            next_health_check: Instant::now() + TRACKER_HEALTH_CHECK_INTERVAL,
            last_healthy: Instant::now(),
        })
    }

    fn lost(message: String) -> WindowTrackerError {
        WindowTrackerError {
            backend: BACKEND_NAME,
            message,
            retryable: true,
        }
    }

    fn check_health(&mut self) -> Result<(), WindowTrackerError> {
        // A restarted GNOME Shell has a new owner, and the new extension
        // instance does not know this subscriber.
        match shell_owner(&self.connection) {
            Ok(owner) if owner == self.shell_owner => {}
            Ok(_) => return Err(Self::lost(GnomeWindowError::ShellRestarted.to_string())),
            Err(error) => return Err(Self::lost(error.to_string())),
        }
        match self.connection.call_method(
            Some(SHELL_NAME),
            TRACKER_PATH,
            Some(TRACKER_IFACE),
            "Ping",
            &(),
        ) {
            Ok(_) => {
                self.last_healthy = Instant::now();
                Ok(())
            }
            Err(error) if is_missing_object(&error) || is_not_subscribed(&error) => {
                Err(Self::lost(format!(
                    "GNOME window-tracker subscription is unavailable: {error}"
                )))
            }
            Err(error) if self.last_healthy.elapsed() >= TRACKER_HEALTH_GRACE => {
                Err(Self::lost(format!(
                    "GNOME Shell did not answer for {} s: {error}",
                    TRACKER_HEALTH_GRACE.as_secs()
                )))
            }
            Err(_) => Ok(()),
        }
    }
}

impl Drop for GnomeWindowTracker {
    fn drop(&mut self) {
        let _ = self.connection.call_method(
            Some(SHELL_NAME),
            TRACKER_PATH,
            Some(TRACKER_IFACE),
            "Unsubscribe",
            &(),
        );
    }
}

impl WindowTracker for GnomeWindowTracker {
    fn name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn next_window_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<Option<WindowContext>>, WindowTrackerError> {
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= self.next_health_check {
                self.check_health()?;
                self.next_health_check = Instant::now() + TRACKER_HEALTH_CHECK_INTERVAL;
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let wait = deadline
                .min(self.next_health_check)
                .saturating_duration_since(now);
            match self.receiver.recv_timeout(wait) {
                Ok(window) => return Ok(Some(window)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Self::lost("window tracker channel closed".into()))
                }
            }
        }
    }
}

/// The extension's state as GNOME Shell reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionState {
    /// Loaded and running.
    Active,
    /// Installed and known to GNOME Shell, but turned off.
    Inactive,
    /// GNOME Shell failed to load it; the string is Shell's error text.
    Error(String),
    /// This GNOME Shell version is not listed in its metadata.
    OutOfDate,
    /// GNOME Shell does not know it: not installed, or installed after this
    /// login (GNOME Shell on Wayland loads new extensions at login).
    Unknown,
    /// Another state number (downloading, enabling, ...).
    Other(u32),
}

/// Shell-wide extension facts, for setup and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionStatus {
    pub state: ExtensionState,
    /// `Some(false)` when user extensions are disabled, `Some(true)` when
    /// enabled, and `None` when Shell did not provide this property.
    pub user_extensions_enabled: Option<bool>,
}

fn extension_state_from_info(
    info: &std::collections::HashMap<String, OwnedValue>,
) -> ExtensionState {
    let number = |key: &str| {
        info.get(key).and_then(|value| {
            f64::try_from(value.clone())
                .ok()
                .or_else(|| i32::try_from(value.clone()).ok().map(f64::from))
                .or_else(|| u32::try_from(value.clone()).ok().map(f64::from))
        })
    };
    let Some(state) = number("state") else {
        return ExtensionState::Unknown;
    };
    // GNOME Shell's ExtensionState: ACTIVE/ENABLED 1, INACTIVE/DISABLED 2,
    // ERROR 3, OUT_OF_DATE 4, UNINSTALLED 99.
    match state as u32 {
        1 => ExtensionState::Active,
        2 => ExtensionState::Inactive,
        3 => ExtensionState::Error(
            info.get("error")
                .and_then(|value| String::try_from(value.clone()).ok())
                .unwrap_or_default(),
        ),
        4 => ExtensionState::OutOfDate,
        99 => ExtensionState::Unknown,
        other => ExtensionState::Other(other),
    }
}

/// Whether a reply means the extension-management interface is not served at
/// this object path, so the next candidate path should be tried. GDBus reports
/// a missing object as `UnknownMethod`.
fn is_wrong_extensions_path(error: &zbus::Error) -> bool {
    matches!(
        error,
        zbus::Error::MethodError(name, _, _) if matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.UnknownObject"
                | "org.freedesktop.DBus.Error.UnknownInterface"
                | "org.freedesktop.DBus.Error.UnknownMethod"
        )
    )
}

/// Run `call` against each candidate extension-management path until one
/// serves the interface; returns the path that answered with the result.
fn on_extensions_path<T>(
    mut call: impl FnMut(&'static str) -> zbus::Result<T>,
) -> zbus::Result<(&'static str, T)> {
    let mut last = None;
    for path in EXTENSIONS_PATHS {
        match call(path) {
            Ok(value) => return Ok((path, value)),
            Err(error) if is_wrong_extensions_path(&error) => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.expect("EXTENSIONS_PATHS is not empty"))
}

fn call_extensions_bool_method(
    connection: &Connection,
    owner: &str,
    method: &str,
) -> Result<bool, GnomeWindowError> {
    let (_, reply) = on_extensions_path(|path| {
        connection.call_method(
            Some(owner),
            path,
            Some(EXTENSIONS_IFACE),
            method,
            &(EXTENSION_UUID,),
        )
    })?;
    Ok(reply.body().deserialize::<bool>()?)
}

/// Ask GNOME Shell about the WayExpand extension. Errors mean GNOME Shell
/// is not running or not answering.
pub fn extension_status() -> Result<ExtensionStatus, GnomeWindowError> {
    let connection = plain_connection()?;
    // Address the Shell found here, not the name a replacement could
    // take over in between.
    let owner = shell_owner(&connection)?;
    let (path, reply) = on_extensions_path(|path| {
        connection.call_method(
            Some(owner.as_str()),
            path,
            Some(EXTENSIONS_IFACE),
            "GetExtensionInfo",
            &(EXTENSION_UUID,),
        )
    })?;
    let info: std::collections::HashMap<String, OwnedValue> = reply.body().deserialize()?;
    let user_extensions_enabled = connection
        .call_method(
            Some(owner.as_str()),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(EXTENSIONS_IFACE, "UserExtensionsEnabled"),
        )
        .ok()
        .and_then(|reply| reply.body().deserialize::<OwnedValue>().ok())
        .and_then(|value| bool::try_from(value).ok());
    Ok(ExtensionStatus {
        state: extension_state_from_info(&info),
        user_extensions_enabled,
    })
}

/// Ask GNOME Shell to enable the extension now. Returns whether Shell
/// accepted; Shell refuses extensions it has not loaded yet (installed
/// after this login).
pub fn enable_extension() -> Result<bool, GnomeWindowError> {
    let connection = plain_connection()?;
    // Address the Shell found here, not the name a replacement could
    // take over in between.
    let owner = shell_owner(&connection)?;
    call_extensions_bool_method(&connection, &owner, "EnableExtension")
}

/// Ask GNOME Shell to disable the extension. Setup uses this only to unwind
/// an activation it attempted when readiness verification subsequently fails.
pub fn disable_extension() -> Result<bool, GnomeWindowError> {
    let connection = plain_connection()?;
    // Address the Shell found here, not the name a replacement could
    // take over in between.
    let owner = shell_owner(&connection)?;
    call_extensions_bool_method(&connection, &owner, "DisableExtension")
}

#[cfg(test)]
mod tests {
    fn source(kind: &str, id: &str) -> (String, String) {
        (kind.to_owned(), id.to_owned())
    }

    fn timing(budget: Duration) -> ActivationTiming {
        ActivationTiming {
            deadline: Instant::now() + budget,
            poll: Duration::from_millis(1),
        }
    }

    fn fast() -> ActivationTiming {
        timing(Duration::from_secs(5))
    }

    /// Drive `confirm_activation` from `xkb:us` to `ibus:wayexpand` with an
    /// acknowledging request, the given read-backs, and user-switch counts
    /// (the last one repeats); returns the result and how many requests
    /// were made.
    /// A switch token of the extension instance `ext`.
    fn tok(count: u32) -> SwitchToken {
        SwitchToken {
            instance: "ext".to_owned(),
            count,
        }
    }

    fn confirm_with_switches(
        reads: &[(&str, &str)],
        switches: &[Option<u32>],
    ) -> (Result<(String, String), GnomeWindowError>, u32) {
        let tokens: Vec<_> = switches.iter().map(|count| count.map(tok)).collect();
        confirm_with_tokens(reads, &tokens)
    }

    fn confirm_with_tokens(
        reads: &[(&str, &str)],
        switches: &[Option<SwitchToken>],
    ) -> (Result<(String, String), GnomeWindowError>, u32) {
        let requested = source("ibus", "wayexpand");
        let mut requests = 0;
        let mut reads = reads.iter().map(|(kind, id)| source(kind, id));
        let mut switch_reads = 0;
        let result = confirm_activation(
            &requested,
            &source("xkb", "us"),
            ActivationCalls {
                request: |_, _: Option<&SwitchToken>| {
                    requests += 1;
                    Ok(requested.clone())
                },
                observe: |_| Ok(reads.next().expect("no more read-backs scripted")),
                user_switches: |_| {
                    let count = switches[switch_reads.min(switches.len() - 1)].clone();
                    switch_reads += 1;
                    Ok(count)
                },
            },
            fast(),
        );
        (result, requests)
    }

    /// As above, with a user who switches nothing.
    fn confirm_with(reads: &[(&str, &str)]) -> (Result<(String, String), GnomeWindowError>, u32) {
        confirm_with_switches(reads, &[Some(7)])
    }

    #[test]
    fn activation_is_confirmed_by_consecutive_read_backs() {
        let ibus = ("ibus", "wayexpand");
        let (result, requests) = confirm_with(&[ibus, ibus, ibus]);
        assert_eq!(result.unwrap(), source("ibus", "wayexpand"));
        assert_eq!(requests, 1);
    }

    #[test]
    fn activation_reverted_by_a_reload_is_requested_again() {
        // GNOME acknowledged, then a manager reload went back to the XKB
        // layout that was active before (the GNOME 51 CI failure). The user
        // switched nothing, so the second request is made and holds.
        let ibus = ("ibus", "wayexpand");
        let (result, requests) = confirm_with(&[ibus, ("xkb", "us"), ibus, ibus, ibus]);
        assert_eq!(result.unwrap(), source("ibus", "wayexpand"));
        assert_eq!(requests, 2);
    }

    #[test]
    fn activation_that_keeps_reverting_names_the_source_gnome_ended_on() {
        let us = ("xkb", "us");
        let (result, requests) = confirm_with(&[us, us, us]);
        match result {
            Err(GnomeWindowError::InputSourceActivationReverted(kind, id)) => {
                assert_eq!((kind.as_str(), id.as_str()), ("xkb", "us"));
            }
            other => panic!("expected a reverted activation, got {other:?}"),
        }
        assert_eq!(requests, ACTIVATION_MAX_REQUESTS);
    }

    #[test]
    fn a_source_someone_chose_during_confirmation_is_not_overridden() {
        // Not the previous source, so not a reload: the user picked it.
        let (result, requests) = confirm_with(&[("ibus", "wayexpand"), ("xkb", "fr")]);
        match result {
            Err(GnomeWindowError::InputSourceChangedDuringActivation(kind, id)) => {
                assert_eq!((kind.as_str(), id.as_str()), ("xkb", "fr"));
            }
            other => panic!("expected the user's choice to be left alone, got {other:?}"),
        }
        assert_eq!(requests, 1, "the activation is not requested again");
    }

    #[test]
    fn every_request_carries_the_switch_count_from_before_the_first() {
        // WE-1210-24: the retry must not let Shell take a fresh baseline,
        // which would accept a switch the user made after our check. Shell
        // gets the count from before the first request every time.
        let requested = source("ibus", "wayexpand");
        let mut expected_seen = Vec::new();
        let mut reads = [("ibus", "wayexpand"), ("xkb", "us"), ("ibus", "wayexpand")]
            .into_iter()
            .chain(std::iter::repeat(("ibus", "wayexpand")))
            .map(|(kind, id)| source(kind, id));
        let result = confirm_activation(
            &requested,
            &source("xkb", "us"),
            ActivationCalls {
                request: |_, expected: Option<&SwitchToken>| {
                    expected_seen.push(expected.cloned());
                    Ok(requested.clone())
                },
                observe: |_| Ok(reads.next().unwrap()),
                user_switches: |_| Ok(Some(tok(11))),
            },
            fast(),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(expected_seen, vec![Some(tok(11)), Some(tok(11))]);

        // Without a count, the plain request is used once, with no retry.
        let mut expected_seen = Vec::new();
        let result = confirm_activation(
            &requested,
            &source("xkb", "us"),
            ActivationCalls {
                request: |_, expected: Option<&SwitchToken>| {
                    expected_seen.push(expected.cloned());
                    Ok(requested.clone())
                },
                observe: |_| Ok(source("xkb", "us")),
                user_switches: |_| Ok(None),
            },
            fast(),
        );
        assert!(matches!(
            result,
            Err(GnomeWindowError::InputSourceActivationReverted(_, _))
        ));
        assert_eq!(expected_seen, vec![None]);
    }

    #[test]
    fn a_conditional_activation_keeps_a_source_the_user_switched_to() {
        let active = ("xkb".to_owned(), "de".to_owned());
        assert!(check_expected_current(&active, None).is_ok());
        assert!(check_expected_current(&active, Some(("xkb", "de"))).is_ok());
        match check_expected_current(&active, Some(("ibus", "wayexpand"))) {
            Err(GnomeWindowError::InputSourceChangedDuringActivation(kind, id)) => {
                assert_eq!((kind.as_str(), id.as_str()), ("xkb", "de"));
            }
            other => panic!("expected the user's source to be kept, got {other:?}"),
        }
    }

    #[test]
    fn a_user_switching_back_to_the_previous_source_is_not_overridden() {
        // The previous source came back and the user-switch count moved:
        // the user switched back on purpose (WE-1210-14).
        let (result, requests) =
            confirm_with_switches(&[("ibus", "wayexpand"), ("xkb", "us")], &[Some(4), Some(5)]);
        match result {
            Err(GnomeWindowError::InputSourceChangedDuringActivation(kind, id)) => {
                assert_eq!((kind.as_str(), id.as_str()), ("xkb", "us"));
            }
            other => panic!("expected the user's switch to be left alone, got {other:?}"),
        }
        assert_eq!(requests, 1, "the activation is not requested again");
    }

    #[test]
    fn switch_protocol_mismatches_get_distinct_remedies() {
        // WE-1211-32: an old extension needs a new login; a newer one needs
        // a newer WayExpand. Neither may fall back to unfenced activation.
        assert!(switch_protocol_verdict(Some(INPUT_SOURCE_SWITCH_PROTOCOL)).is_ok());
        for old in [None, Some(0)] {
            assert!(matches!(
                switch_protocol_verdict(old),
                Err(GnomeWindowError::InputSourceSwitchProtocolOutdated)
            ));
        }
        match switch_protocol_verdict(Some(INPUT_SOURCE_SWITCH_PROTOCOL + 1)) {
            Err(error @ GnomeWindowError::InputSourceSwitchProtocolNewer(_)) => {
                assert!(error.to_string().contains("update WayExpand"));
            }
            other => panic!("{other:?}"),
        }
        assert!(GnomeWindowError::InputSourceSwitchProtocolOutdated
            .to_string()
            .contains("log out and back in"));
    }

    #[test]
    fn shell_gets_a_deadline_before_our_own_on_the_same_clock() {
        // WE-1211-07: the deadline Shell enforces is on CLOCK_MONOTONIC (as
        // g_get_monotonic_time()) and ends before WayExpand stops waiting.
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let now_us = now.tv_sec * 1_000_000 + now.tv_nsec / 1_000;
        let deadline = shell_deadline_us(Instant::now() + Duration::from_secs(2));
        let ahead = deadline - now_us;
        assert!(
            (1_700_000..=1_760_000).contains(&ahead),
            "2 s less the 250 ms margin, got {ahead} us"
        );
        // A deadline nearer than the margin is already past for Shell.
        let ahead = shell_deadline_us(Instant::now() + Duration::from_millis(200)) - now_us;
        assert!(ahead <= 10_000, "{ahead} us");
        // However long the calls before the request take (a slow
        // connection), the deadline Shell gets is the one fixed at the start.
        let fixed = Instant::now() + Duration::from_secs(1);
        let first = shell_deadline_us(fixed);
        std::thread::sleep(Duration::from_millis(60));
        let later = shell_deadline_us(fixed);
        assert!((later - first).abs() <= 5_000, "{first} vs {later}");
        // The expired answer is its own error, not a failure or a success.
        assert!(matches!(
            activation_call_error(zbus::Error::MethodError(
                zbus::names::OwnedErrorName::try_from(ACTIVATION_EXPIRED_ERROR).unwrap(),
                None,
                zbus::message::Message::method_call("/", "Ping")
                    .unwrap()
                    .build(&())
                    .unwrap(),
            )),
            GnomeWindowError::InputSourceActivationExpired
        ));
    }

    #[test]
    fn an_extension_reloaded_during_activation_is_a_change_not_a_retry() {
        // WE-1210-31: the extension was disabled and enabled again between
        // the two reads; its new counter starts afresh and can show the
        // same number. A different instance is a change, never a match.
        let before = tok(2);
        let after = SwitchToken {
            instance: "ext-reloaded".to_owned(),
            count: 2,
        };
        let (result, requests) = confirm_with_tokens(
            &[("ibus", "wayexpand"), ("xkb", "us")],
            &[Some(before), Some(after)],
        );
        assert!(
            matches!(
                result,
                Err(GnomeWindowError::InputSourceChangedDuringActivation(_, _))
            ),
            "{result:?}"
        );
        assert_eq!(requests, 1, "the activation is not requested again");
    }

    #[test]
    fn an_extension_that_cannot_tell_user_switches_gets_no_retry() {
        // An older extension (or an unwatchable manager): a reload and the
        // user switching back look the same, so do not request again.
        for switches in [[None, None], [Some(3), None], [None, Some(3)]] {
            let (result, requests) =
                confirm_with_switches(&[("ibus", "wayexpand"), ("xkb", "us")], &switches);
            assert!(
                matches!(
                    result,
                    Err(GnomeWindowError::InputSourceActivationReverted(_, _))
                ),
                "{switches:?}: {result:?}"
            );
            assert_eq!(requests, 1, "{switches:?}");
        }
    }

    /// Confirm with read-backs that each take `read`, before a deadline
    /// `budget` from now.
    fn confirm_slowly(
        read: Duration,
        budget: Duration,
    ) -> Result<(String, String), GnomeWindowError> {
        let requested = source("ibus", "wayexpand");
        confirm_activation(
            &requested,
            &source("xkb", "us"),
            ActivationCalls {
                request: |_, _: Option<&SwitchToken>| Ok(requested.clone()),
                observe: |_| {
                    std::thread::sleep(read);
                    Ok(requested.clone())
                },
                user_switches: |_| Ok(Some(tok(0))),
            },
            timing(budget),
        )
    }

    #[test]
    fn a_budget_that_ends_after_one_good_read_is_unconfirmed() {
        // The first read already uses up the budget.
        let result = confirm_slowly(Duration::from_millis(250), Duration::from_millis(200));
        assert!(matches!(
            result,
            Err(GnomeWindowError::InputSourceActivationUnconfirmed)
        ));
    }

    #[test]
    fn a_budget_that_ends_after_two_good_reads_is_unconfirmed() {
        // Two reads fit, the third does not have ACTIVATION_MIN_CALL left.
        let result = confirm_slowly(Duration::from_millis(150), Duration::from_millis(350));
        assert!(matches!(
            result,
            Err(GnomeWindowError::InputSourceActivationUnconfirmed)
        ));
    }

    #[test]
    fn a_last_confirming_read_that_returns_late_is_unconfirmed() {
        // Two quick reads, then the third starts in time (more than
        // ACTIVATION_MIN_CALL left) but returns after the deadline
        // (WE-1210-13): it must not count.
        let requested = source("ibus", "wayexpand");
        let mut reads = 0;
        let result = confirm_activation(
            &requested,
            &source("xkb", "us"),
            ActivationCalls {
                request: |_, _: Option<&SwitchToken>| Ok(requested.clone()),
                observe: |remaining| {
                    reads += 1;
                    if reads == ACTIVATION_STABLE_READS {
                        std::thread::sleep(remaining + Duration::from_millis(20));
                    }
                    Ok(requested.clone())
                },
                user_switches: |_| Ok(Some(tok(0))),
            },
            timing(Duration::from_millis(400)),
        );
        assert_eq!(reads, ACTIVATION_STABLE_READS);
        assert!(
            matches!(
                result,
                Err(GnomeWindowError::InputSourceActivationUnconfirmed)
            ),
            "{result:?}"
        );
    }

    #[test]
    fn the_deadline_includes_time_spent_before_confirmation() {
        // The deadline is set before the preliminary calls; if they used it
        // up, confirmation does not get a fresh budget.
        let timing = timing(Duration::from_millis(150));
        let preliminary = timing.call(|remaining| {
            std::thread::sleep(remaining.saturating_sub(Duration::from_millis(80)));
            Ok(())
        });
        assert!(preliminary.is_ok());
        let requested = source("ibus", "wayexpand");
        let result = confirm_activation(
            &requested,
            &source("xkb", "us"),
            ActivationCalls {
                request: |_,
                          _: Option<&SwitchToken>|
                 -> Result<(String, String), GnomeWindowError> {
                    panic!("no request with less than ACTIVATION_MIN_CALL left")
                },
                observe: |_| -> Result<(String, String), GnomeWindowError> {
                    panic!("nothing to observe")
                },
                user_switches: |_| -> Result<Option<SwitchToken>, GnomeWindowError> {
                    panic!("no call with less than ACTIVATION_MIN_CALL left")
                },
            },
            timing,
        );
        assert!(matches!(
            result,
            Err(GnomeWindowError::InputSourceActivationUnconfirmed)
        ));
        // A preliminary call that returns late fails as unconfirmed too,
        // even when it succeeded.
        let late = self::timing(Duration::from_millis(120)).call(|remaining| {
            std::thread::sleep(remaining + Duration::from_millis(10));
            Ok(())
        });
        assert!(matches!(
            late,
            Err(GnomeWindowError::InputSourceActivationUnconfirmed)
        ));
    }

    #[test]
    fn every_call_gets_no_more_than_the_time_left() {
        let requested = source("ibus", "wayexpand");
        let budget = Duration::from_secs(2);
        let given = std::cell::RefCell::new(Vec::new());
        let mut reads = 0;
        let result = confirm_activation(
            &requested,
            &source("xkb", "us"),
            ActivationCalls {
                request: |remaining, _: Option<&SwitchToken>| {
                    given.borrow_mut().push(remaining);
                    Ok(requested.clone())
                },
                observe: |remaining| {
                    given.borrow_mut().push(remaining);
                    reads += 1;
                    Ok(requested.clone())
                },
                user_switches: |remaining| {
                    given.borrow_mut().push(remaining);
                    Ok(Some(tok(0)))
                },
            },
            timing(budget),
        );
        assert!(result.is_ok());
        assert_eq!(reads, ACTIVATION_STABLE_READS);
        let given = given.into_inner();
        assert!(given.iter().all(|remaining| *remaining <= budget));
        assert!(given.windows(2).all(|pair| pair[1] <= pair[0]), "{given:?}");
    }

    #[test]
    fn connecting_and_calling_together_never_exceed_the_time_left() {
        for millis in [0, 1, 99, 100, 400, 1_000, 4_000, 12_000, 60_000] {
            let remaining = Duration::from_millis(millis);
            let (connect, method) = split_call_budget(remaining);
            assert!(connect + method <= remaining, "{remaining:?}");
            assert!(connect <= DBUS_CONNECTION_TIMEOUT);
            assert!(method <= DBUS_INPUT_SOURCE_METHOD_TIMEOUT);
            if remaining >= ACTIVATION_MIN_CALL && remaining <= DBUS_INPUT_SOURCE_METHOD_TIMEOUT {
                assert!(method >= remaining / 2, "the call gets most of it");
            }
        }
    }

    #[test]
    fn the_extension_stopping_for_a_user_switch_names_their_choice() {
        let error = activation_call_error(zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from(USER_SWITCHED_ERROR).unwrap(),
            Some("ibus:xkb:us::eng".into()),
            zbus::message::Message::method_call("/", "Ping")
                .unwrap()
                .build(&())
                .unwrap(),
        ));
        match error {
            GnomeWindowError::InputSourceChangedDuringActivation(kind, id) => {
                assert_eq!((kind.as_str(), id.as_str()), ("ibus", "xkb:us::eng"));
            }
            other => panic!("expected the user's choice, got {other:?}"),
        }
    }

    #[test]
    fn an_acknowledgement_for_another_source_is_a_failure() {
        let result = confirm_activation(
            &source("xkb", "de"),
            &source("xkb", "us"),
            ActivationCalls {
                request: |_, _: Option<&SwitchToken>| Ok(source("xkb", "us")),
                observe: |_| -> Result<(String, String), GnomeWindowError> {
                    panic!("nothing to confirm after a wrong acknowledgement")
                },
                user_switches: |_| Ok(Some(tok(0))),
            },
            fast(),
        );
        assert!(matches!(
            result,
            Err(GnomeWindowError::InputSourceActivationFailed)
        ));
    }

    use super::*;
    use std::collections::HashMap;

    #[test]
    fn client_app_id_cannot_claim_a_reserved_process_identity() {
        let window = window_context(
            "Process-Executable:/usr/bin/konsole".into(),
            "Terminal".into(),
            "42".into(),
        )
        .unwrap();
        assert_eq!(window.app_id, None);
    }

    #[test]
    fn empty_report_means_no_window_and_ids_are_namespaced() {
        assert_eq!(
            window_context(String::new(), String::new(), String::new()),
            None
        );
        let window =
            window_context("org.gnome.TextEditor".into(), "notes".into(), "42".into()).unwrap();
        assert_eq!(window.app_id.as_deref(), Some("org.gnome.TextEditor"));
        assert_eq!(window.title.as_deref(), Some("notes"));
        assert_eq!(window.instance_id.as_deref(), Some("mutter:42"));
        // A window without an app ID fails closed for app filters but keeps
        // its title for explicit title_contains filters.
        let untitled = window_context(String::new(), "dialog".into(), "7".into()).unwrap();
        assert!(untitled.app_id.is_none());
    }

    #[test]
    fn only_the_current_shell_owner_may_report_windows() {
        assert!(is_shell_sender(Some(":1.20"), ":1.20"));
        assert!(!is_shell_sender(Some(":1.99"), ":1.20"));
        assert!(!is_shell_sender(None, ":1.20"));
    }

    #[test]
    fn extension_states_follow_gnome_shell_numbers() {
        let info = |state: f64| {
            HashMap::from([(
                "state".to_owned(),
                OwnedValue::try_from(zbus::zvariant::Value::from(state)).unwrap(),
            )])
        };
        assert_eq!(
            extension_state_from_info(&info(1.0)),
            ExtensionState::Active
        );
        assert_eq!(
            extension_state_from_info(&info(2.0)),
            ExtensionState::Inactive
        );
        assert_eq!(
            extension_state_from_info(&info(4.0)),
            ExtensionState::OutOfDate
        );
        assert_eq!(
            extension_state_from_info(&info(99.0)),
            ExtensionState::Unknown
        );
        assert_eq!(
            extension_state_from_info(&HashMap::new()),
            ExtensionState::Unknown
        );
        assert!(matches!(
            extension_state_from_info(&info(3.0)),
            ExtensionState::Error(_)
        ));

        let signed_state = HashMap::from([(
            "state".to_owned(),
            OwnedValue::try_from(zbus::zvariant::Value::from(1_i32)).unwrap(),
        )]);
        assert_eq!(
            extension_state_from_info(&signed_state),
            ExtensionState::Active
        );
    }

    #[test]
    fn missing_objects_are_definite_but_timeouts_are_not() {
        let missing = zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from("org.freedesktop.DBus.Error.UnknownObject")
                .unwrap(),
            None,
            zbus::message::Message::method_call("/", "Ping")
                .unwrap()
                .build(&())
                .unwrap(),
        );
        assert!(is_missing_object(&missing));
        let not_subscribed = zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from("org.freedesktop.DBus.Error.AccessDenied")
                .unwrap(),
            None,
            zbus::message::Message::method_call("/", "Ping")
                .unwrap()
                .build(&())
                .unwrap(),
        );
        assert!(is_not_subscribed(&not_subscribed));
        assert!(!is_missing_object(&zbus::Error::InputOutput(
            std::io::Error::from(std::io::ErrorKind::TimedOut).into()
        )));
        assert!(!is_not_subscribed(&zbus::Error::InputOutput(
            std::io::Error::from(std::io::ErrorKind::TimedOut).into()
        )));
    }

    #[test]
    fn bundled_extension_matches_this_tracker() {
        let [(_, metadata), (_, script), (_, queue), (_, keyboard)] = extension_files();
        let tracker_source = include_str!("lib.rs");
        assert!(metadata.contains(EXTENSION_UUID));
        assert!(script.contains(TRACKER_PATH));
        assert!(script.contains(TRACKER_IFACE));
        assert!(script.contains("org.wayexpand.WindowTracker1"));
        assert!(script.contains(&format!("PROTOCOL_VERSION = {PROTOCOL_VERSION}")));
        let build_id = bundled_extension_build_identity();
        assert!(metadata.contains(&format!("\"x-wayexpand-build-id\": \"{build_id}\"")));
        assert!(script.contains("get BuildIdentity()"));
        assert!(script.contains("this.metadata['x-wayexpand-build-id']"));
        assert!(script.contains("<method name=\"Ping\"/>"));
        assert!(script.contains("PingAsync"));
        assert!(script.contains("<method name=\"GetActiveInputSource\">"));
        assert!(script.contains("<method name=\"ActivateInputSource\">"));
        assert!(script.contains("<method name=\"SubscribeWithTitles\">"));
        assert!(script.contains("this._subscribe(invocation, false)"));
        assert!(script.contains("uid, ownUid, executable, GLib.get_home_dir()"));
        assert!(script.contains("GLib.getenv('WAYEXPAND_GNOME_TEST_CLIENTS')"));
        assert!(script.contains("GetConnectionUnixUser",));
        assert!(script.contains("GetActiveInputSourceAsync(_parameters, invocation) {\n        this._withAuthorizedClient(invocation"));
        assert!(script.contains("GetActiveKeyboardLayoutAsync(_parameters, invocation) {\n        this._withAuthorizedClient(invocation"));
        assert!(script.contains("ActivateInputSourceAsync([kind, id], invocation) {\n        this._withAuthorizedClient(invocation"));
        assert!(script.contains("attempts >= 80"));
        assert!(script.contains("attempts % 5 === 0"));
        assert!(script.contains("GLib.timeout_add(GLib.PRIORITY_DEFAULT, 100"));
        assert!(script.contains("available sources:"));
        assert!(keyboard.contains("availableSources"));
        assert!(tracker_source.contains(
            "const DBUS_INPUT_SOURCE_METHOD_TIMEOUT: Duration = Duration::from_secs(12);"
        ));
        assert!(
            tracker_source.contains("deadline: Instant::now() + DBUS_INPUT_SOURCE_METHOD_TIMEOUT")
        );
        assert!(script.contains(
            "invocation.return_error_literal(Gio.DBusError, Gio.DBusError.ACCESS_DENIED"
        ));
        assert!(script.contains("InputSourceControlVersion"));
        assert!(script.contains("GetActiveKeyboardLayout"));
        assert!(script.contains("new GLib.Variant('(ssssas)'"));
        assert!(script.contains("source.xkbId"));
        assert!(script.contains("keyboardLayoutSettings(manager)"));
        assert!(keyboard.contains("manager?._settings"));
        assert!(keyboard.contains("typeof manager.reload !== 'function'"));
        assert!(keyboard.contains("typeof source.activate !== 'function'"));
        assert!(queue.contains("settings.keyboardModel"));
        assert!(queue.contains("settings.keyboardOptions"));
        assert!(queue.contains("model = 'pc105'"));
        assert!(script.contains("KeyboardLayoutVersion"));
        assert!(script.contains("activeSource(Keyboard)"));
        assert!(!script.contains("org.gnome.desktop.input-sources current"));
        assert!(script.contains("LatestOnlyDelivery"));
        assert!(queue.contains("class LatestOnlyDelivery"));
    }

    fn method_error(name: &str) -> zbus::Error {
        zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from(name).unwrap(),
            None,
            zbus::message::Message::method_call("/", "Ping")
                .unwrap()
                .build(&())
                .unwrap(),
        )
    }

    #[test]
    fn extension_calls_fall_back_to_the_shell_object_path() {
        // GNOME Shell 50 serves org.gnome.Shell.Extensions only at
        // /org/gnome/Shell; GDBus answers the old path with UnknownMethod.
        let mut tried = Vec::new();
        let (path, value) = on_extensions_path(|path| {
            tried.push(path);
            if path == "/org/gnome/Shell" {
                Ok(7)
            } else {
                Err(method_error("org.freedesktop.DBus.Error.UnknownMethod"))
            }
        })
        .unwrap();
        assert_eq!((path, value), ("/org/gnome/Shell", 7));
        assert_eq!(tried, EXTENSIONS_PATHS);
    }

    #[test]
    fn extension_calls_stop_at_the_first_answering_path_or_real_error() {
        let mut calls = 0;
        let (path, _) = on_extensions_path(|_| {
            calls += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!((path, calls), (EXTENSIONS_PATHS[0], 1));

        let mut calls = 0;
        let error = on_extensions_path::<()>(|_| {
            calls += 1;
            Err(method_error("org.freedesktop.DBus.Error.AccessDenied"))
        })
        .unwrap_err();
        assert_eq!(calls, 1);
        assert!(!is_wrong_extensions_path(&error));

        let error = on_extensions_path::<()>(|_| {
            Err(method_error("org.freedesktop.DBus.Error.UnknownObject"))
        })
        .unwrap_err();
        assert!(is_wrong_extensions_path(&error));
    }
}
