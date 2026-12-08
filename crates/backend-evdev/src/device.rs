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
    if device
        .name()
        .is_some_and(|name| name.starts_with("WayExpand virtual keyboard"))
    {
        return false;
    }
    let Some(keys) = device.supported_keys() else {
        return false;
    };
    keys.contains(KeyCode::KEY_A)
        && keys.contains(KeyCode::KEY_Z)
        && keys.contains(KeyCode::KEY_SPACE)
}

/// Resolve the logind/udev seat assigned to an evdev node. On Linux, devices
/// without an explicit ID_SEAT belong to the default seat0. An explicit
/// WAYEXPAND_SEAT must match this assignment so capture cannot silently read
/// keyboards belonging to a different user seat than Wayland injection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeatMembership {
    Selected,
    Different,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeniedNodeAssessment {
    Keyboard,
    NotKeyboard,
    Incomplete,
}

fn assess_denied_node(seat: SeatMembership, keyboard: Option<bool>) -> DeniedNodeAssessment {
    match (seat, keyboard) {
        (SeatMembership::Different, _) | (SeatMembership::Selected, Some(false)) => {
            DeniedNodeAssessment::NotKeyboard
        }
        (SeatMembership::Selected, Some(true)) => DeniedNodeAssessment::Keyboard,
        (SeatMembership::Selected, None) | (SeatMembership::Unknown, _) => {
            DeniedNodeAssessment::Incomplete
        }
    }
}

fn seat_membership(selected: &str, udev_properties: Option<&str>) -> SeatMembership {
    let assigned = udev_properties
        .and_then(|data| {
            data.lines()
                .find_map(|line| line.strip_prefix("E:ID_SEAT="))
        })
        .unwrap_or("seat0");
    if assigned == selected {
        SeatMembership::Selected
    } else {
        SeatMembership::Different
    }
}

fn seat_membership_udev_result(
    selected: &str,
    properties: Result<&str, ErrorKind>,
) -> SeatMembership {
    match properties {
        Ok(properties) => seat_membership(selected, Some(properties)),
        // An absent udev record means no explicit ID_SEAT, which Linux
        // assigns to seat0. Other read errors leave the device's seat
        // unknown and must not make it eligible for capture.
        Err(ErrorKind::NotFound) => seat_membership(selected, None),
        Err(_) => SeatMembership::Unknown,
    }
}

fn selected_seat_name(configured: Option<&str>) -> &str {
    configured
        .filter(|seat| !seat.trim().is_empty())
        .unwrap_or("seat0")
}

fn device_seat_membership(path: &Path, selected: &str) -> SeatMembership {
    let Ok(metadata) = std::fs::metadata(path) else {
        return SeatMembership::Unknown;
    };
    let device = metadata.rdev();
    let major = ((device >> 8) & 0x0fff) | ((device >> 32) & 0xffff_f000);
    let minor = (device & 0x00ff) | ((device >> 12) & 0xffff_ff00);
    let udev_path = format!("/run/udev/data/c{major}:{minor}");
    match std::fs::read_to_string(udev_path) {
        Ok(properties) => seat_membership_udev_result(selected, Ok(&properties)),
        Err(error) => seat_membership_udev_result(selected, Err(error.kind())),
    }
}

/// Permission-denied event nodes cannot be opened through evdev, but the
/// kernel's sysfs capability bitmap remains readable for distinguishing a
/// keyboard from an unrelated mouse or touch device.
fn denied_node_keyboard_state(path: &Path) -> Option<bool> {
    let name = path.file_name()?;
    let sysfs_device = Path::new("/sys/class/input").join(name).join("device");
    let device_name = std::fs::read_to_string(sysfs_device.join("name")).ok();
    let capabilities = Path::new("/sys/class/input")
        .join(name)
        .join("device/capabilities/key");
    let bits = std::fs::read_to_string(capabilities).ok();
    denied_node_keyboard_state_from_metadata(device_name.as_deref(), bits.as_deref())
}

fn denied_node_keyboard_state_from_metadata(
    device_name: Option<&str>,
    key_bitmap: Option<&str>,
) -> Option<bool> {
    match device_name? {
        name if name.starts_with("WayExpand virtual keyboard") => return Some(false),
        _ => {}
    }
    sysfs_bitmap_keyboard_state(key_bitmap?)
}

fn sysfs_bitmap_keyboard_state(bitmap: &str) -> Option<bool> {
    let mut words = Vec::new();
    for word in bitmap.split_whitespace() {
        words.push(u64::from_str_radix(word, 16).ok()?);
    }
    if words.is_empty() {
        return None;
    }
    let word_bits = kernel_word_bits()?;
    Some(
        [KeyCode::KEY_A, KeyCode::KEY_Z, KeyCode::KEY_SPACE]
            .into_iter()
            .all(|key| bitmap_contains(bitmap, key.0 as u32, word_bits)),
    )
}

fn kernel_word_bits() -> Option<u32> {
    let mut utsname: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut utsname) } != 0 {
        return None;
    }
    let machine = unsafe { std::ffi::CStr::from_ptr(utsname.machine.as_ptr()) }
        .to_str()
        .ok()?;
    kernel_word_bits_for_machine(machine)
}

fn kernel_word_bits_for_machine(machine: &str) -> Option<u32> {
    match machine {
        "x86_64" | "aarch64" | "aarch64_be" | "arm64" | "ia64" | "loongarch64" | "mips64"
        | "mips64el" | "ppc64" | "ppc64le" | "powerpc64" | "powerpc64le" | "riscv64" | "s390x"
        | "sparc64" => Some(64),
        "i386" | "i486" | "i586" | "i686" | "arm" | "riscv32" | "mips" | "mipsel" | "ppc"
        | "powerpc" | "sparc" | "s390" => Some(32),
        value if value.starts_with("armv") => Some(32),
        _ => None,
    }
}

/// Parse Linux's space-separated, most-significant-word-first sysfs bitmap.
/// `word_bits` is the kernel's unsigned-long width (the host word size).
fn bitmap_contains(bitmap: &str, bit: u32, word_bits: u32) -> bool {
    if word_bits == 0 || word_bits > 64 {
        return false;
    }
    let words = bitmap.split_whitespace().collect::<Vec<_>>();
    let word_from_right = (bit / word_bits) as usize;
    let Some(index) = words.len().checked_sub(word_from_right + 1) else {
        return false;
    };
    let Ok(word) = u64::from_str_radix(words[index], 16) else {
        return false;
    };
    word & (1u64 << (bit % word_bits)) != 0
}

/// Discovery outcome, distinguishing "no keyboard hardware present" from
/// "keyboards exist but none were readable" so callers (notably `doctor`)
/// can give an actionable permission message instead of a generic failure.
pub struct Discovery {
    pub keyboards: Vec<KeyboardDevice>,
    /// Number of permission-denied event nodes whose sysfs key bitmap and
    /// udev seat metadata identify them as keyboards on the selected seat.
    pub permission_denied_keyboard_count: usize,
    /// Denied nodes on the selected seat whose keyboard identity could not be
    /// determined because sysfs metadata was unavailable or malformed.
    pub permission_check_incomplete_count: usize,
    pub input_directory_present: bool,
}

impl Discovery {
    pub fn access_state(&self) -> super::KeyboardAccess {
        if !self.keyboards.is_empty() {
            super::KeyboardAccess::Available
        } else if self.permission_denied_keyboard_count > 0 {
            super::KeyboardAccess::PermissionRequired
        } else if self.permission_check_incomplete_count > 0 {
            super::KeyboardAccess::PermissionCheckIncomplete
        } else if self.input_directory_present {
            super::KeyboardAccess::NoKeyboardDetected
        } else {
            super::KeyboardAccess::UnsupportedEnvironment
        }
    }
}

pub fn discover_keyboards() -> Discovery {
    let mut keyboards = Vec::new();
    let mut permission_denied_keyboard_count = 0;
    let mut permission_check_incomplete_count = 0;
    let configured_seat = std::env::var("WAYEXPAND_SEAT").ok();
    // Match Wayland's automatic default-seat behavior. Reading every evdev
    // seat while injection targets one compositor seat could let another
    // user's keyboard trigger output into the selected seat's focused app.
    let selected_seat = selected_seat_name(configured_seat.as_deref());
    for (path, device) in evdev::enumerate() {
        if !is_keyboard(&device)
            || device_seat_membership(&path, selected_seat) != SeatMembership::Selected
        {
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
                if let Err(error) = std::fs::File::open(&path) {
                    if error.kind() == ErrorKind::PermissionDenied {
                        let assessment = assess_denied_node(
                            device_seat_membership(&path, selected_seat),
                            denied_node_keyboard_state(&path),
                        );
                        match assessment {
                            DeniedNodeAssessment::Keyboard => permission_denied_keyboard_count += 1,
                            DeniedNodeAssessment::NotKeyboard => {}
                            DeniedNodeAssessment::Incomplete => {
                                permission_check_incomplete_count += 1
                            }
                        }
                    }
                }
            }
        }
    }
    Discovery {
        keyboards,
        permission_denied_keyboard_count,
        permission_check_incomplete_count,
        input_directory_present: Path::new("/dev/input").is_dir(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        assess_denied_node, bitmap_contains, denied_node_keyboard_state_from_metadata,
        kernel_word_bits_for_machine, seat_membership, seat_membership_udev_result,
        selected_seat_name, sysfs_bitmap_keyboard_state, DeniedNodeAssessment, Discovery,
        SeatMembership,
    };
    use std::io::ErrorKind;

    #[test]
    fn discovery_distinguishes_permission_hardware_and_environment_states() {
        let inaccessible = Discovery {
            keyboards: Vec::new(),
            permission_denied_keyboard_count: 1,
            permission_check_incomplete_count: 0,
            input_directory_present: true,
        };
        assert_eq!(
            inaccessible.access_state(),
            super::super::KeyboardAccess::PermissionRequired
        );
        let empty = Discovery {
            keyboards: Vec::new(),
            permission_denied_keyboard_count: 0,
            permission_check_incomplete_count: 0,
            input_directory_present: true,
        };
        assert_eq!(
            empty.access_state(),
            super::super::KeyboardAccess::NoKeyboardDetected
        );
        let unsupported = Discovery {
            keyboards: Vec::new(),
            permission_denied_keyboard_count: 0,
            permission_check_incomplete_count: 0,
            input_directory_present: false,
        };
        assert_eq!(
            unsupported.access_state(),
            super::super::KeyboardAccess::UnsupportedEnvironment
        );
        let metadata_unavailable = Discovery {
            keyboards: Vec::new(),
            permission_denied_keyboard_count: 0,
            permission_check_incomplete_count: 1,
            input_directory_present: true,
        };
        assert_eq!(
            metadata_unavailable.access_state(),
            super::super::KeyboardAccess::PermissionCheckIncomplete
        );
    }

    #[test]
    fn evdev_capture_defaults_to_the_wayland_default_seat() {
        assert_eq!(selected_seat_name(None), "seat0");
        assert_eq!(selected_seat_name(Some("  ")), "seat0");
        assert_eq!(selected_seat_name(Some("desk-seat")), "desk-seat");
    }

    #[test]
    fn sysfs_bitmap_parser_handles_kernel_word_widths_and_keyboards() {
        // KEY_A, KEY_Z, and KEY_SPACE are bits 30, 44, and 57.
        assert!(bitmap_contains("200100040000000", 30, 64));
        assert!(bitmap_contains("200100040000000", 44, 64));
        assert!(bitmap_contains("200100040000000", 57, 64));
        assert!(!bitmap_contains("200100040000000", 31, 64));

        assert!(bitmap_contains("2001000 40000000", 30, 32));
        assert!(bitmap_contains("2001000 40000000", 44, 32));
        assert!(bitmap_contains("2001000 40000000", 57, 32));
        assert!(!bitmap_contains("2001000 40000000", 31, 32));
        assert!(!bitmap_contains("invalid", 30, 64));
        assert_eq!(sysfs_bitmap_keyboard_state("200100040000000"), Some(true));
        assert_eq!(sysfs_bitmap_keyboard_state("200000000000000"), Some(false));
        assert_eq!(sysfs_bitmap_keyboard_state("not-a-bitmap"), None);
        assert_eq!(sysfs_bitmap_keyboard_state(""), None);
        assert_eq!(denied_node_keyboard_state_from_metadata(None, None), None);
        assert_eq!(
            denied_node_keyboard_state_from_metadata(Some("USB Keyboard"), Some("200100040000000")),
            Some(true)
        );
        assert_eq!(
            denied_node_keyboard_state_from_metadata(
                Some("WayExpand virtual keyboard (test)"),
                Some("200100040000000")
            ),
            Some(false)
        );
    }

    #[test]
    fn kernel_word_width_uses_kernel_architecture_not_userspace_width() {
        assert_eq!(kernel_word_bits_for_machine("x86_64"), Some(64));
        assert_eq!(kernel_word_bits_for_machine("i686"), Some(32));
        assert_eq!(kernel_word_bits_for_machine("aarch64"), Some(64));
        assert_eq!(kernel_word_bits_for_machine("armv7l"), Some(32));
        assert_eq!(kernel_word_bits_for_machine("unknown-arch"), None);
    }

    #[test]
    fn evdev_capture_matches_configured_udev_seat() {
        assert_eq!(
            seat_membership("desk-seat", Some("E:ID_SEAT=desk-seat\n")),
            SeatMembership::Selected
        );
        assert_eq!(
            seat_membership("seat0", Some("E:ID_SEAT=seat1\n")),
            SeatMembership::Different
        );
        assert_eq!(seat_membership("seat0", None), SeatMembership::Selected);
        assert_eq!(
            seat_membership("desk-seat", None),
            SeatMembership::Different
        );
    }

    #[test]
    fn udev_lookup_errors_do_not_default_unknown_devices_to_seat0() {
        assert_eq!(
            seat_membership_udev_result("seat0", Err(ErrorKind::NotFound)),
            SeatMembership::Selected
        );
        assert_eq!(
            seat_membership_udev_result("seat0", Err(ErrorKind::PermissionDenied)),
            SeatMembership::Unknown
        );
        assert_eq!(
            seat_membership_udev_result("desk-seat", Err(ErrorKind::NotFound)),
            SeatMembership::Different
        );
    }

    #[test]
    fn denied_node_diagnostics_keep_unknown_seat_as_incomplete() {
        assert_eq!(
            assess_denied_node(SeatMembership::Selected, Some(true)),
            DeniedNodeAssessment::Keyboard
        );
        assert_eq!(
            assess_denied_node(SeatMembership::Different, Some(true)),
            DeniedNodeAssessment::NotKeyboard
        );
        assert_eq!(
            assess_denied_node(SeatMembership::Unknown, Some(true)),
            DeniedNodeAssessment::Incomplete
        );
        assert_eq!(
            assess_denied_node(SeatMembership::Selected, None),
            DeniedNodeAssessment::Incomplete
        );
        assert_eq!(
            assess_denied_node(SeatMembership::Selected, Some(false)),
            DeniedNodeAssessment::NotKeyboard
        );
    }
}
