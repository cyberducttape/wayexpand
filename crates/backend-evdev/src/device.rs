//! Thin adapter over `/dev/input/eventN` device discovery and reads. Kept
//! separate from `lib.rs` so the event-translation state machine in `lib.rs`
//! stays unit-testable without a real device.

use std::ffi::CStr;
use std::io::ErrorKind;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use evdev::{Device, KeyCode};

pub(super) trait KeyboardDeviceAccess: Send {
    fn path(&self) -> &Path;
    fn name(&self) -> Option<&str>;
    fn as_fd(&self) -> BorrowedFd<'_>;
    fn fetch_events(&mut self, events: &mut Vec<evdev::InputEvent>) -> std::io::Result<()>;
    /// Whether this device stamps its events with `CLOCK_BOOTTIME`.
    fn boottime_timestamps(&self) -> bool {
        false
    }
    /// The Caps Lock and Num Lock LEDs, which the compositor keeps in step
    /// with its lock state. Each lock is `None` when the device has no such
    /// LED or the LEDs cannot be read.
    fn lock_leds(&self) -> LockLeds {
        LockLeds::default()
    }
}

/// Lock LED state read from a keyboard; `None` where it is unknown.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct LockLeds {
    pub caps: Option<bool>,
    pub num: Option<bool>,
}

pub struct KeyboardDevice {
    path: PathBuf,
    device: Device,
    boottime: bool,
}

/// Ask the kernel to stamp this descriptor's events with `CLOCK_BOOTTIME`
/// (`EVIOCSCLOCKID`) instead of the wall clock, which can jump. Unlike
/// `CLOCK_MONOTONIC` it keeps counting through suspend, so keys queued before
/// a suspend are old after resume. The setting belongs to this open
/// descriptor only. Returns whether the kernel agreed.
fn use_boottime_clock(device: &Device) -> bool {
    use std::os::fd::AsRawFd;
    // _IOW('E', 0xa0, int)
    const EVIOCSCLOCKID: libc::c_ulong = 0x4004_45a0;
    let clock: libc::c_int = libc::CLOCK_BOOTTIME;
    // SAFETY: the descriptor is open for the lifetime of `device`, and the
    // kernel reads one int from the pointer, which outlives the call.
    unsafe {
        libc::ioctl(
            device.as_raw_fd(),
            EVIOCSCLOCKID as _,
            &clock as *const libc::c_int,
        ) == 0
    }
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
    fn boottime_timestamps(&self) -> bool {
        self.boottime
    }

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

    fn lock_leds(&self) -> LockLeds {
        let Some(supported) = self.device.supported_leds() else {
            return LockLeds::default();
        };
        let has_caps = supported.contains(evdev::LedCode::LED_CAPSL);
        let has_num = supported.contains(evdev::LedCode::LED_NUML);
        if !has_caps && !has_num {
            return LockLeds::default();
        }
        // A failed read leaves both unknown, to be read again later.
        let Ok(lit) = self.device.get_led_state() else {
            return LockLeds::default();
        };
        LockLeds {
            caps: has_caps.then(|| lit.contains(evdev::LedCode::LED_CAPSL)),
            num: has_num.then(|| lit.contains(evdev::LedCode::LED_NUML)),
        }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeatMembership {
    Selected,
    Other,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyboardIdentity {
    Keyboard,
    NotKeyboard,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeniedNodeAccess {
    PermissionRequired,
    DetectionIncomplete,
    Ignore,
}

fn classify_denied_node(identity: KeyboardIdentity, seat: SeatMembership) -> DeniedNodeAccess {
    match (identity, seat) {
        (KeyboardIdentity::Keyboard, SeatMembership::Selected) => {
            DeniedNodeAccess::PermissionRequired
        }
        (KeyboardIdentity::NotKeyboard, _) | (_, SeatMembership::Other) => DeniedNodeAccess::Ignore,
        _ => DeniedNodeAccess::DetectionIncomplete,
    }
}

fn seat_membership(selected: &str, properties: Result<&str, ErrorKind>) -> SeatMembership {
    match properties {
        Ok(properties) => {
            let assigned = properties
                .lines()
                .find_map(|line| line.strip_prefix("E:ID_SEAT="))
                .unwrap_or("seat0");
            if assigned == selected {
                SeatMembership::Selected
            } else {
                SeatMembership::Other
            }
        }
        // An existing udev record without ID_SEAT means the default seat, but
        // a missing record can be a hotplug or restricted-runtime race. Do not
        // authorize capture from that incomplete evidence.
        Err(ErrorKind::NotFound) => SeatMembership::Unknown,
        Err(_) => SeatMembership::Unknown,
    }
}

fn kernel_word_bits() -> Option<u32> {
    // `usize::BITS` belongs to this process and can disagree with the kernel
    // that formats sysfs bitmaps (for example, 32-bit userspace on a 64-bit
    // kernel). uname reports the running kernel architecture.
    let mut uts = MaybeUninit::<libc::utsname>::zeroed();
    // SAFETY: uname initializes the provided utsname on success.
    if unsafe { libc::uname(uts.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: uname returned success, so the structure and NUL-terminated
    // machine field are initialized.
    let machine = unsafe { CStr::from_ptr(uts.assume_init_ref().machine.as_ptr()) }
        .to_str()
        .ok()?;
    if matches!(machine, "x86_64" | "s390x" | "loongarch64")
        || machine.starts_with("aarch64")
        || machine.starts_with("riscv64")
        || machine.starts_with("ppc64")
        || machine.starts_with("mips64")
    {
        Some(64)
    } else if matches!(machine, "i386" | "i486" | "i586" | "i686")
        || machine.starts_with("arm")
        || machine.starts_with("riscv32")
        || machine.starts_with("mips")
        || machine.starts_with("ppc")
    {
        Some(32)
    } else {
        None
    }
}

fn bitmap_contains_key(bitmap: &str, key: u16, kernel_word_bits: u32) -> Option<bool> {
    // sysfs prints one hexadecimal word per kernel `unsigned long`; use the
    // kernel word width rather than inferring it from the userspace process.
    let mut offset = 0u32;
    for word in bitmap.split_ascii_whitespace().rev() {
        if !matches!(kernel_word_bits, 32 | 64) {
            return None;
        }
        let value = u64::from_str_radix(word, 16).ok()?;
        if word.len() > usize::try_from(kernel_word_bits / 4).ok()? {
            return None;
        }
        let key = u32::from(key);
        if key >= offset && key < offset.saturating_add(kernel_word_bits) {
            return Some(value & (1u64 << (key - offset)) != 0);
        }
        offset = offset.saturating_add(kernel_word_bits);
    }
    Some(false)
}

fn denied_node_keyboard_identity(path: &Path) -> KeyboardIdentity {
    let Some(event_name) = path.file_name().and_then(|name| name.to_str()) else {
        return KeyboardIdentity::Unknown;
    };
    let sysfs = Path::new("/sys/class/input")
        .join(event_name)
        .join("device");
    let Ok(name) = std::fs::read_to_string(sysfs.join("name")) else {
        return KeyboardIdentity::Unknown;
    };
    if name.trim().starts_with("WayExpand virtual keyboard") {
        return KeyboardIdentity::NotKeyboard;
    }
    let Ok(bitmap) = std::fs::read_to_string(sysfs.join("capabilities/key")) else {
        return KeyboardIdentity::Unknown;
    };
    let Some(kernel_word_bits) = kernel_word_bits() else {
        return KeyboardIdentity::Unknown;
    };
    match [KeyCode::KEY_A, KeyCode::KEY_Z, KeyCode::KEY_SPACE]
        .into_iter()
        .map(|key| bitmap_contains_key(&bitmap, key.code(), kernel_word_bits))
        .collect::<Option<Vec<_>>>()
    {
        Some(keys) => {
            if keys.into_iter().all(|supported| supported) {
                KeyboardIdentity::Keyboard
            } else {
                KeyboardIdentity::NotKeyboard
            }
        }
        None => KeyboardIdentity::Unknown,
    }
}

fn selected_seat_name_from(configured: Option<&str>) -> &str {
    configured
        .filter(|seat| !seat.trim().is_empty())
        .unwrap_or("seat0")
}

/// Seat selected for raw capture and output. New uinput devices currently
/// land on seat0; other seats are rejected until they can be assigned safely.
pub fn selected_seat_name() -> String {
    selected_seat_name_from(std::env::var("WAYEXPAND_SEAT").ok().as_deref()).to_owned()
}

fn uinput_seat_supported(seat: &str) -> bool {
    seat == "seat0"
}

pub fn uinput_output_seat_supported() -> bool {
    uinput_seat_supported(&selected_seat_name())
}

fn device_seat(path: &Path, selected: &str) -> SeatMembership {
    let Ok(metadata) = std::fs::metadata(path) else {
        return SeatMembership::Unknown;
    };
    let device = metadata.rdev();
    let major = ((device >> 8) & 0x0fff) | ((device >> 32) & 0xffff_f000);
    let minor = (device & 0x00ff) | ((device >> 12) & 0xffff_ff00);
    let udev_path = format!("/run/udev/data/c{major}:{minor}");
    let properties = std::fs::read_to_string(udev_path);
    seat_membership(
        selected,
        properties.as_deref().map_err(|error| error.kind()),
    )
}

pub fn device_belongs_to_selected_seat(path: &Path) -> bool {
    device_seat(path, &selected_seat_name()) == SeatMembership::Selected
}

/// Discovery outcome, distinguishing confirmed keyboards, possible permission
/// blockers, incomplete device metadata, and no keyboard hardware so callers
/// can give an accurate recovery action.
pub struct Discovery {
    pub keyboards: Vec<KeyboardDevice>,
    /// Number of selected-seat keyboards confirmed from sysfs whose event
    /// nodes returned PermissionDenied.
    pub permission_denied_event_count: usize,
    /// At least one inaccessible event node had missing or unreadable
    /// keyboard/seat metadata, so its relevance to this seat is unknown.
    pub detection_incomplete: bool,
    pub input_directory_present: bool,
}

impl Discovery {
    pub fn access_state(&self) -> super::KeyboardAccess {
        access_state(
            self.keyboards.len(),
            self.permission_denied_event_count,
            self.detection_incomplete,
            self.input_directory_present,
        )
    }
}

fn access_state(
    readable_keyboards: usize,
    permission_denied_event_count: usize,
    detection_incomplete: bool,
    input_directory_present: bool,
) -> super::KeyboardAccess {
    if readable_keyboards > 0 && permission_denied_event_count > 0 {
        // Capture keeps working on the readable keyboards, but the denied
        // one would silently never expand, so this must stay visible.
        super::KeyboardAccess::PartiallyAvailable
    } else if readable_keyboards > 0 && detection_incomplete {
        // An inaccessible node that could not be classified may be a
        // keyboard that never expands. Not confirmed, so not "partial", but
        // not "every keyboard works" either.
        super::KeyboardAccess::PartiallyUnverified
    } else if readable_keyboards > 0 {
        super::KeyboardAccess::Available
    } else if permission_denied_event_count > 0 {
        super::KeyboardAccess::PermissionRequired
    } else if detection_incomplete {
        super::KeyboardAccess::DetectionIncomplete
    } else if input_directory_present {
        super::KeyboardAccess::NoKeyboardDetected
    } else {
        super::KeyboardAccess::UnsupportedEnvironment
    }
}

/// Inventory every keyboard on the selected seat, including those whose event
/// nodes deny access, so a working built-in keyboard cannot hide a blocked
/// external one.
pub fn discover_keyboards() -> Discovery {
    discover()
}

/// The capture loop's periodic hotplug rescan. It takes the full inventory,
/// so a keyboard plugged in later without access is reported too, and
/// records the access state for the daemon's status.
#[cfg_attr(test, allow(dead_code))]
pub fn rescan_keyboards() -> Vec<KeyboardDevice> {
    let discovery = discover_keyboards();
    super::note_keyboard_access(discovery.access_state());
    discovery.keyboards
}

fn discover() -> Discovery {
    let mut keyboards = Vec::new();
    let mut permission_denied_event_count = 0;
    let mut detection_incomplete = false;
    let configured_seat = std::env::var("WAYEXPAND_SEAT").ok();
    // Match Wayland's automatic default-seat behavior. Reading every evdev
    // seat while injection targets one compositor seat could let another
    // user's keyboard trigger output into the selected seat's focused app.
    let selected_seat = selected_seat_name_from(configured_seat.as_deref());
    for (path, device) in evdev::enumerate() {
        if !is_keyboard(&device) {
            continue;
        }
        match device_seat(&path, selected_seat) {
            SeatMembership::Selected => {
                let boottime = use_boottime_clock(&device);
                if !boottime {
                    tracing::debug!(
                        path = %path.display(),
                        "keyboard does not accept boot-time event timestamps"
                    );
                }
                keyboards.push(KeyboardDevice {
                    path,
                    device,
                    boottime,
                });
            }
            SeatMembership::Other => {}
            SeatMembership::Unknown => detection_incomplete = true,
        }
    }
    // evdev::enumerate() silently skips paths it could not open (including
    // ones denied by permissions), so re-scan the directory ourselves to
    // tell "no keyboard hardware" apart from "a keyboard exists but this
    // user cannot read it". This runs even when a keyboard is readable: a
    // laptop keyboard with access must not hide an external one without.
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
                    let identity = denied_node_keyboard_identity(&path);
                    let seat = device_seat(&path, selected_seat);
                    match classify_denied_node(identity, seat) {
                        DeniedNodeAccess::PermissionRequired => {
                            permission_denied_event_count += 1;
                        }
                        DeniedNodeAccess::DetectionIncomplete => {
                            detection_incomplete = true;
                        }
                        DeniedNodeAccess::Ignore => {}
                    }
                }
            }
        }
    }
    Discovery {
        keyboards,
        permission_denied_event_count,
        detection_incomplete,
        input_directory_present: Path::new("/dev/input").is_dir(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        access_state, bitmap_contains_key, classify_denied_node, is_wayexpand_virtual_device,
        seat_membership, selected_seat_name_from, uinput_seat_supported, DeniedNodeAccess,
        Discovery, KeyboardIdentity, SeatMembership,
    };
    use std::io::ErrorKind;

    #[test]
    fn discovery_distinguishes_permission_hardware_and_environment_states() {
        let inaccessible = Discovery {
            keyboards: Vec::new(),
            permission_denied_event_count: 1,
            detection_incomplete: false,
            input_directory_present: true,
        };
        assert_eq!(
            inaccessible.access_state(),
            super::super::KeyboardAccess::PermissionRequired
        );
        let empty = Discovery {
            keyboards: Vec::new(),
            permission_denied_event_count: 0,
            detection_incomplete: false,
            input_directory_present: true,
        };
        assert_eq!(
            empty.access_state(),
            super::super::KeyboardAccess::NoKeyboardDetected
        );
        let unsupported = Discovery {
            keyboards: Vec::new(),
            permission_denied_event_count: 0,
            detection_incomplete: false,
            input_directory_present: false,
        };
        assert_eq!(
            unsupported.access_state(),
            super::super::KeyboardAccess::UnsupportedEnvironment
        );
        let incomplete = Discovery {
            keyboards: Vec::new(),
            permission_denied_event_count: 0,
            detection_incomplete: true,
            input_directory_present: true,
        };
        assert_eq!(
            incomplete.access_state(),
            super::super::KeyboardAccess::DetectionIncomplete
        );
    }

    #[test]
    fn a_readable_keyboard_does_not_hide_a_denied_one() {
        use super::super::KeyboardAccess;
        assert_eq!(
            access_state(1, 1, false, true),
            KeyboardAccess::PartiallyAvailable
        );
        assert!(KeyboardAccess::PartiallyAvailable.has_readable_keyboard());
        assert_eq!(access_state(2, 0, false, true), KeyboardAccess::Available);
        // An unclassifiable denied node is not a confirmed keyboard, but it
        // may be one that never expands: never report it as full access.
        assert_eq!(
            access_state(1, 0, true, true),
            KeyboardAccess::PartiallyUnverified
        );
        assert!(KeyboardAccess::PartiallyUnverified.has_readable_keyboard());
        assert_eq!(
            access_state(1, 1, true, true),
            KeyboardAccess::PartiallyAvailable,
            "a confirmed denied keyboard outranks an unclassified node"
        );
        assert_eq!(
            access_state(0, 1, false, true),
            KeyboardAccess::PermissionRequired
        );
    }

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
        assert_eq!(
            seat_membership("desk-seat", Ok("E:ID_SEAT=desk-seat\n")),
            SeatMembership::Selected
        );
        assert_eq!(
            seat_membership("seat0", Ok("E:ID_SEAT=seat1\n")),
            SeatMembership::Other
        );
        assert_eq!(
            seat_membership("seat0", Err(ErrorKind::NotFound)),
            SeatMembership::Unknown
        );
        assert_eq!(
            seat_membership("desk-seat", Err(ErrorKind::NotFound)),
            SeatMembership::Unknown
        );
    }

    #[test]
    fn missing_udev_records_do_not_authorize_default_seat_capture() {
        assert_eq!(
            seat_membership("seat0", Err(ErrorKind::NotFound)),
            SeatMembership::Unknown
        );
        assert_eq!(
            seat_membership("seat0", Err(ErrorKind::PermissionDenied)),
            SeatMembership::Unknown
        );
        assert_eq!(
            seat_membership("desk-seat", Err(ErrorKind::NotFound)),
            SeatMembership::Unknown
        );
    }

    #[test]
    fn inaccessible_device_seat_is_three_valued() {
        assert_eq!(
            seat_membership("seat0", Ok("E:ID_SEAT=seat0\n")),
            SeatMembership::Selected
        );
        assert_eq!(
            seat_membership("seat0", Ok("E:ID_SEAT=seat1\n")),
            SeatMembership::Other
        );
        assert_eq!(
            seat_membership("seat0", Err(ErrorKind::PermissionDenied)),
            SeatMembership::Unknown
        );
    }

    #[test]
    fn permission_guidance_requires_a_confirmed_keyboard_on_selected_seat() {
        assert_eq!(
            classify_denied_node(KeyboardIdentity::Keyboard, SeatMembership::Selected),
            DeniedNodeAccess::PermissionRequired
        );
        assert_eq!(
            classify_denied_node(KeyboardIdentity::NotKeyboard, SeatMembership::Selected),
            DeniedNodeAccess::Ignore
        );
        assert_eq!(
            classify_denied_node(KeyboardIdentity::Keyboard, SeatMembership::Other),
            DeniedNodeAccess::Ignore
        );
        assert_eq!(
            classify_denied_node(KeyboardIdentity::Keyboard, SeatMembership::Unknown),
            DeniedNodeAccess::DetectionIncomplete
        );
        assert_eq!(
            classify_denied_node(KeyboardIdentity::Unknown, SeatMembership::Selected),
            DeniedNodeAccess::DetectionIncomplete
        );
    }

    #[test]
    fn sysfs_key_bitmap_handles_kernel_word_width_not_userspace_width() {
        // KEY_A (30) is in the low 32-bit word; KEY_Z (44) and SPACE (57)
        // are in the adjacent high word.
        assert_eq!(bitmap_contains_key("02001000 40000000", 30, 32), Some(true));
        assert_eq!(bitmap_contains_key("02001000 40000000", 44, 32), Some(true));
        assert_eq!(bitmap_contains_key("02001000 40000000", 57, 32), Some(true));
        // The same bits in a single 64-bit kernel word.
        assert_eq!(bitmap_contains_key("200100040000000", 30, 64), Some(true));
        assert_eq!(bitmap_contains_key("200100040000000", 44, 64), Some(true));
        assert_eq!(bitmap_contains_key("200100040000000", 57, 64), Some(true));
        assert_eq!(bitmap_contains_key("2000000", 57, 64), Some(false));
        assert_eq!(bitmap_contains_key("not-hex", 30, 64), None);
    }
}
