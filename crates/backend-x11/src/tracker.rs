//! The focused window from the window manager's EWMH `_NET_ACTIVE_WINDOW`
//! root property.
//!
//! The application identity is, in order: `_GTK_APPLICATION_ID` (GTK
//! applications; the same value they use as their Wayland app ID),
//! `_KDE_NET_WM_DESKTOP_FILE` (KDE applications' desktop file name), and
//! otherwise the class part of `WM_CLASS`. Each is set by the client itself,
//! as an app ID is on Wayland. The title (`_NET_WM_NAME`, else `WM_NAME`) is
//! read only when a `title_contains:` filter needs it.
//!
//! The instance ID is the window's XID. The X server never hands the same
//! XID to two live windows, so a focus change between two windows of one
//! application is still seen as a change.

use std::{
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use wayexpand_core::{WindowContext, WindowIdentitySource, WindowTracker, WindowTrackerError};
use x11rb::{
    connection::Connection as _,
    protocol::{
        xproto::{AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, Window},
        Event,
    },
    rust_connection::RustConnection,
};

use crate::{check_cancelled, connect, intern, next_event, X11Error};

pub const BACKEND_NAME: &str = "X11 EWMH";

/// Longest identity or title kept; longer values are cut at a character
/// boundary. Real values are far shorter.
const MAX_PROPERTY_BYTES: u32 = 1024;

struct Atoms {
    net_active_window: u32,
    net_supported: u32,
    net_wm_name: u32,
    utf8_string: u32,
    gtk_application_id: u32,
    kde_desktop_file: u32,
}

impl Atoms {
    fn intern(conn: &RustConnection) -> Result<Self, X11Error> {
        Ok(Self {
            net_active_window: intern(conn, "_NET_ACTIVE_WINDOW")?,
            net_supported: intern(conn, "_NET_SUPPORTED")?,
            net_wm_name: intern(conn, "_NET_WM_NAME")?,
            utf8_string: intern(conn, "UTF8_STRING")?,
            gtk_application_id: intern(conn, "_GTK_APPLICATION_ID")?,
            kde_desktop_file: intern(conn, "_KDE_NET_WM_DESKTOP_FILE")?,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Focused {
    window: Option<Window>,
    context: Option<WindowContext>,
    identity: WindowIdentitySource,
}

pub struct X11WindowTracker {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
    include_titles: bool,
    current: Focused,
    pending: Option<Option<WindowContext>>,
}

impl X11WindowTracker {
    /// A bounded, side-effect-free check that a window manager publishes the
    /// active window on this display.
    pub fn probe() -> Result<(), X11Error> {
        Self::connect(None, false).map(drop)
    }

    pub fn new() -> Result<Self, X11Error> {
        Self::new_cancellable_with_titles(None, false)
    }

    pub fn new_cancellable(cancelled: Option<&AtomicBool>) -> Result<Self, X11Error> {
        Self::new_cancellable_with_titles(cancelled, false)
    }

    /// Titles are kept only when the configuration has a `title_contains`
    /// filter; app-ID matching needs none.
    pub fn new_with_titles(include_titles: bool) -> Result<Self, X11Error> {
        Self::new_cancellable_with_titles(None, include_titles)
    }

    pub fn new_cancellable_with_titles(
        cancelled: Option<&AtomicBool>,
        include_titles: bool,
    ) -> Result<Self, X11Error> {
        let mut tracker = Self::connect(cancelled, include_titles)?;
        tracker.pending = Some(tracker.current.context.clone());
        Ok(tracker)
    }

    fn connect(cancelled: Option<&AtomicBool>, include_titles: bool) -> Result<Self, X11Error> {
        let (conn, screen) = connect(cancelled)?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::intern(&conn)?;
        check_cancelled(cancelled)?;
        // An EWMH window manager lists the hints it maintains on the root
        // window. Without _NET_ACTIVE_WINDOW there, focus is unknown and
        // app-scoped snippets must not match.
        let supported = conn
            .get_property(false, root, atoms.net_supported, AtomEnum::ATOM, 0, 4096)?
            .reply()?;
        if !supported
            .value32()
            .is_some_and(|mut atoms_| atoms_.any(|atom| atom == atoms.net_active_window))
        {
            return Err(X11Error::NoWindowManager);
        }
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?
        .check()?;
        let mut tracker = Self {
            conn,
            root,
            atoms,
            include_titles,
            current: Focused::default(),
            pending: None,
        };
        tracker.current = tracker.read_focus()?;
        tracker.watch(tracker.current.window);
        Ok(tracker)
    }

    fn active_window(&self) -> Result<Option<Window>, X11Error> {
        let reply = self
            .conn
            .get_property(
                false,
                self.root,
                self.atoms.net_active_window,
                AtomEnum::WINDOW,
                0,
                1,
            )?
            .reply()?;
        Ok(reply
            .value32()
            .and_then(|mut values| values.next())
            .filter(|&window| window != 0))
    }

    /// A property of `window` as text, or `None` when it is unset or the
    /// window is gone.
    fn text_property(&self, window: Window, property: u32, type_: u32) -> Option<Vec<u8>> {
        let reply = self
            .conn
            .get_property(false, window, property, type_, 0, MAX_PROPERTY_BYTES / 4)
            .ok()?
            .reply()
            .ok()?;
        (reply.format == 8 && !reply.value.is_empty()).then_some(reply.value)
    }

    fn read_focus(&self) -> Result<Focused, X11Error> {
        let Some(window) = self.active_window()? else {
            return Ok(Focused::default());
        };
        let utf8 = self.atoms.utf8_string;
        let string: u32 = AtomEnum::STRING.into();
        let mut identity = WindowIdentitySource::Unavailable;
        let mut app_id = None;
        for (property, type_, source) in [
            (
                self.atoms.gtk_application_id,
                utf8,
                WindowIdentitySource::DesktopFileName,
            ),
            (
                self.atoms.kde_desktop_file,
                utf8,
                WindowIdentitySource::DesktopFileName,
            ),
        ] {
            if let Some(value) = self
                .text_property(window, property, type_)
                .and_then(|value| identity_value(&value))
            {
                app_id = Some(value);
                identity = source;
                break;
            }
        }
        if app_id.is_none() {
            if let Some(class) = self
                .text_property(window, AtomEnum::WM_CLASS.into(), string)
                .and_then(|value| wm_class(&value))
            {
                app_id = Some(class);
                identity = WindowIdentitySource::ResourceClass;
            }
        }
        let title = if self.include_titles {
            self.text_property(window, self.atoms.net_wm_name, utf8)
                .or_else(|| {
                    self.text_property(window, AtomEnum::WM_NAME.into(), AtomEnum::ANY.into())
                })
                .map(|value| text(&value))
                .filter(|title| !title.is_empty())
        } else {
            None
        };
        Ok(Focused {
            window: Some(window),
            context: Some(WindowContext {
                app_id,
                title,
                instance_id: Some(format!("x11:{window:#x}")),
            }),
            identity,
        })
    }

    /// Follow property changes of the focused window (its identity or
    /// title may be set after it is mapped).
    fn watch(&self, window: Option<Window>) {
        if let Some(window) = window {
            // Fails harmlessly if the window has gone; the error arrives as
            // an event and is dropped.
            let _ = self.conn.change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            );
        }
    }

    fn unwatch(&self, window: Option<Window>) {
        if let Some(window) = window.filter(|&window| window != self.root) {
            let _ = self.conn.change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            );
        }
    }

    fn refresh(&mut self) -> Result<Option<Option<WindowContext>>, X11Error> {
        let next = self.read_focus()?;
        if next == self.current {
            return Ok(None);
        }
        if next.window != self.current.window {
            self.unwatch(self.current.window);
            self.watch(next.window);
        }
        self.current = next;
        Ok(Some(self.current.context.clone()))
    }

    fn relevant(&self, event: &Event) -> bool {
        match event {
            Event::PropertyNotify(event) if event.window == self.root => {
                event.atom == self.atoms.net_active_window
            }
            Event::PropertyNotify(event) => Some(event.window) == self.current.window,
            _ => false,
        }
    }
}

fn lost(error: X11Error) -> WindowTrackerError {
    WindowTrackerError {
        backend: BACKEND_NAME,
        message: error.to_string(),
        retryable: true,
    }
}

impl WindowTracker for X11WindowTracker {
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
            let Some(event) = next_event(&self.conn, deadline).map_err(lost)? else {
                return Ok(None);
            };
            if !self.relevant(&event) {
                continue;
            }
            // Coalesce a burst (a window manager sets several properties per
            // focus change) into one read.
            while let Some(event) = self.conn.poll_for_event().map_err(|e| lost(e.into()))? {
                let _ = event;
            }
            if let Some(update) = self.refresh().map_err(lost)? {
                return Ok(Some(update));
            }
            if self.conn.flush().is_err() || Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }
}

/// `WM_CLASS` is "instance\0class\0"; the class names the application.
fn wm_class(value: &[u8]) -> Option<String> {
    let mut parts = value.split(|&byte| byte == 0);
    let _instance = parts.next()?;
    identity_value(parts.next()?)
}

/// An identity value as text: trimmed, non-empty, and free of control
/// characters, which no real application ID contains.
fn identity_value(value: &[u8]) -> Option<String> {
    let value = text(value);
    let value = value.trim();
    (!value.is_empty() && !value.chars().any(char::is_control)).then(|| value.to_owned())
}

fn text(value: &[u8]) -> String {
    let value = value.split(|&byte| byte == 0).next().unwrap_or_default();
    String::from_utf8_lossy(value).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wm_class_names_the_application_by_its_class() {
        assert_eq!(
            wm_class(b"navigator\0firefox\0").as_deref(),
            Some("firefox")
        );
        assert_eq!(
            wm_class(b"gnome-terminal-server\0Gnome-terminal\0").as_deref(),
            Some("Gnome-terminal")
        );
        assert_eq!(wm_class(b"only-instance\0"), None);
        assert_eq!(wm_class(b"x\0\0"), None);
        assert_eq!(wm_class(b""), None);
    }

    #[test]
    fn identity_values_reject_control_characters() {
        assert_eq!(
            identity_value(b"org.gnome.TextEditor").as_deref(),
            Some("org.gnome.TextEditor")
        );
        assert_eq!(
            identity_value(b"  org.kde.kate \0").as_deref(),
            Some("org.kde.kate")
        );
        assert_eq!(identity_value(b"a\nb"), None);
        assert_eq!(identity_value(b"   "), None);
    }
}
