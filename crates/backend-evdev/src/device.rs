//! Thin adapter over `/dev/input/eventN` device discovery and reads. Kept
//! separate from `lib.rs` so the event-translation state machine in `lib.rs`
//! stays unit-testable without a real device.

use std::io::ErrorKind;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use evdev::{Device, KeyCode};

pub(super) trait KeyboardDeviceAccess: Send {
    fn path(&self) -> &Path;
    fn name(&self) -> Option<&str>;
    fn as_fd(&self) -> BorrowedFd<'_>;
    fn fetch_events(&mut self, events: &mut Vec<evdev::InputEvent>) -> std::io::Result<()>;
}

pub struct KeyboardDevice {
    path: PathBuf,
    device: Device,
}

impl KeyboardDevice {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name(&self) -> Option<&str> {
        self.device.name()
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.device.as_fd()
    }

    pub fn fetch_events(&mut self, events: &mut Vec<evdev::InputEvent>) -> std::io::Result<()> {
        events.clear();
        events.extend(self.device.fetch_events()?);
        Ok(())
    }
}

impl KeyboardDeviceAccess for KeyboardDevice {
    fn path(&self) -> &Path {
        KeyboardDevice::path(self)
    }

    fn name(&self) -> Option<&str> {
        KeyboardDevice::name(self)
    }

    fn as_fd(&self) -> BorrowedFd<'_> {
        KeyboardDevice::as_fd(self)
    }

    fn fetch_events(&mut self, events: &mut Vec<evdev::InputEvent>) -> std::io::Result<()> {
        KeyboardDevice::fetch_events(self, events)
    }
}

/// A device counts as a keyboard only if it exposes the alphabetic key
/// range and Space. This excludes mice with a handful of extra buttons,
/// power/lid switches, and other `EV_KEY`-capable but non-keyboard devices
/// that would otherwise be swept up by a bare "supports EV_KEY" check.
fn is_keyboard(device: &Device) -> bool {
    // Never feed WayExpand's own uinput output back into the raw capture
    // matcher; it would otherwise recursively trigger expansions.
    if is_wayexpand_virtual_device(device.name()) {
        return false;
    }
    let Some(keys) = device.supported_keys() else {
        return false;
    };
    keys.contains(KeyCode::KEY_A)
        && keys.contains(KeyCode::KEY_Z)
        && keys.contains(KeyCode::KEY_SPACE)
}

fn is_wayexpand_virtual_device(name: Option<&str>) -> bool {
    name.is_some_and(|name| name.starts_with("WayExpand virtual keyboard"))
}

/// Resolve the logind/udev seat assigned to an evdev node. On Linux, devices
/// without an explicit ID_SEAT belong to the default seat0. An explicit
/// WAYEXPAND_SEAT must match this assignment so capture cannot silently read
/// keyboards belonging to a different user seat than Wayland injection.
fn seat_matches(selected: &str, udev_properties: Option<&str>) -> bool {
    let assigned = udev_properties
        .and_then(|data| {
            data.lines()
                .find_map(|line| line.strip_prefix("E:ID_SEAT="))
        })
        .unwrap_or("seat0");
    assigned == selected
}

fn seat_matches_udev_result(selected: &str, properties: Result<&str, ErrorKind>) -> bool {
    match properties {
        Ok(properties) => seat_matches(selected, Some(properties)),
        // An absent udev record means no explicit ID_SEAT, which Linux
        // assigns to seat0. Other read errors leave the device's seat
        // unknown and must not make it eligible for capture.
        Err(ErrorKind::NotFound) => seat_matches(selected, None),
        Err(_) => false,
    }
}

fn selected_seat_name_from(configured: Option<&str>) -> &str {
    configured
        .filter(|seat| !seat.trim().is_empty())
        .unwrap_or("seat0")
}

/// The seat used by both raw capture and output. Linux assigns newly created
/// uinput devices to seat0 unless a compositor-specific integration moves
/// them, which this backend does not currently perform.
pub fn selected_seat_name() -> String {
    selected_seat_name_from(std::env::var("WAYEXPAND_SEAT").ok().as_deref()).to_owned()
}

fn uinput_seat_supported(seat: &str) -> bool {
    seat == "seat0"
}

/// Whether a uinput virtual device can be assigned to the selected seat by
/// the current platform integration. At present only the default seat is
/// established; other seats must fail closed.
pub fn uinput_output_seat_supported() -> bool {
    uinput_seat_supported(&selected_seat_name())
}

fn belongs_to_seat(path: &Path, selected: &str) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    let device = metadata.rdev();
    let major = ((device >> 8) & 0x0fff) | ((device >> 32) & 0xffff_f000);
    let minor = (device & 0x00ff) | ((device >> 12) & 0xffff_ff00);
    let udev_path = format!("/run/udev/data/c{major}:{minor}");
    match std::fs::read_to_string(udev_path) {
        Ok(properties) => seat_matches_udev_result(selected, Ok(&properties)),
        Err(error) => seat_matches_udev_result(selected, Err(error.kind())),
    }
}

/// Whether an event node is assigned to the same seat as WayExpand's raw
/// capture. Injection backends use this before reading keyboard state so an
/// unrelated seat cannot suppress or alter output.
pub fn device_belongs_to_selected_seat(path: &Path) -> bool {
    belongs_to_seat(path, &selected_seat_name())
}

/// Discovery outcome, distinguishing "no keyboard hardware present" from
/// "keyboards exist but none were readable" so callers (notably `doctor`)
/// can give an actionable permission message instead of a generic failure.
pub struct Discovery {
    pub keyboards: Vec<KeyboardDevice>,
    /// Event nodes that could not be opened. Their device capabilities are
    /// unknown, so this is evidence of a possible permission problem rather
    /// than a count of confirmed keyboards.
    pub unreadable_event_paths: Vec<PathBuf>,
}

pub fn discover_keyboards() -> Discovery {
    let mut keyboards = Vec::new();
    let mut unreadable_event_paths = Vec::new();
    let configured_seat = std::env::var("WAYEXPAND_SEAT").ok();
    // Match Wayland's automatic default-seat behavior. Reading every evdev
    // seat while injection targets one compositor seat could let another
    // user's keyboard trigger output into the selected seat's focused app.
    let selected_seat = selected_seat_name_from(configured_seat.as_deref());
    for (path, device) in evdev::enumerate() {
        if !is_keyboard(&device) || !belongs_to_seat(&path, selected_seat) {
            continue;
        }
        keyboards.push(KeyboardDevice { path, device });
    }
    // evdev::enumerate() silently skips paths it could not open (including
    // ones denied by permissions), so re-scan the directory ourselves to
    // tell "no keyboard hardware" apart from "a keyboard exists but this
    // user cannot read it".
    if keyboards.is_empty() {
        if let Ok(entries) = std::fs::read_dir("/dev/input") {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                if !name.starts_with("event") {
                    continue;
                }
                if std::fs::File::open(&path).is_err() {
                    unreadable_event_paths.push(path);
                }
            }
        }
    }
    Discovery {
        keyboards,
        unreadable_event_paths,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        is_wayexpand_virtual_device, seat_matches, seat_matches_udev_result,
        selected_seat_name_from, uinput_seat_supported,
    };
    use std::io::ErrorKind;

    #[test]
    fn evdev_capture_defaults_to_the_wayland_default_seat() {
        assert_eq!(selected_seat_name_from(None), "seat0");
        assert_eq!(selected_seat_name_from(Some("  ")), "seat0");
        assert_eq!(selected_seat_name_from(Some("desk-seat")), "desk-seat");
    }

    #[test]
    fn uinput_output_is_only_verified_for_the_default_seat() {
        assert!(uinput_seat_supported("seat0"));
        assert!(!uinput_seat_supported("seat1"));
        assert!(!uinput_seat_supported("desk-seat"));
    }

    #[test]
    fn capture_excludes_wayexpand_uinput_device_but_not_other_keyboards() {
        assert!(is_wayexpand_virtual_device(Some(
            "WayExpand virtual keyboard (seat0)"
        )));
        assert!(!is_wayexpand_virtual_device(Some("USB Keyboard")));
        assert!(!is_wayexpand_virtual_device(None));
    }

    #[test]
    fn evdev_capture_matches_configured_udev_seat() {
        assert!(seat_matches("desk-seat", Some("E:ID_SEAT=desk-seat\n")));
        assert!(!seat_matches("seat0", Some("E:ID_SEAT=seat1\n")));
        assert!(seat_matches("seat0", None));
        assert!(!seat_matches("desk-seat", None));
    }

    #[test]
    fn udev_lookup_errors_do_not_default_unknown_devices_to_seat0() {
        assert!(seat_matches_udev_result("seat0", Err(ErrorKind::NotFound)));
        assert!(!seat_matches_udev_result(
            "seat0",
            Err(ErrorKind::PermissionDenied)
        ));
        assert!(!seat_matches_udev_result(
            "desk-seat",
            Err(ErrorKind::NotFound)
        ));
    }
}
