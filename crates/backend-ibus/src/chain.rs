//! End-to-end checks of the IBus route, one link at a time.
//!
//! Each check names the link that failed and the exact fix, so a user (or
//! `wayexpand setup`) never needs a D-Bus monitor to find out why the IBus
//! engine is not expanding. Checks read the *running* ibus-daemon's own
//! environment where it matters: IBus loads components from its own
//! `IBUS_COMPONENT_PATH`, not from the caller's.

use crate::{
    availability::{
        component_directories_for, executable_in_path, ibus_registry_contains_engine,
        COMPONENT_FILE_NAMES, ENGINE_NAME,
    },
    global_engine_selected,
    service::BUS_NAME,
    telemetry::{read_status, IbusStatusReading},
};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, OnceLock},
    thread,
    time::Duration,
};
use wayexpand_core::DesktopName;
use wayexpand_process_supervisor::{configure_process_group, ChildSupervisor};

const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_ENVIRON_BYTES: u64 = 256 * 1024;
const IBUS_COREDUMP_SAMPLE_LIMIT: usize = 20;
/// The KWin Virtual Keyboard entry that launches IBus with Wayland support.
pub const KWIN_IBUS_INPUT_METHOD: &str =
    "/usr/share/applications/org.freedesktop.IBus.Panel.Wayland.Gtk3.desktop";

/// What an unattended GNOME setup finish requires of one preflight check.
/// Shared by the CLI that produces `ibus status --json` and the GUI that
/// decides from it whether a setup paused for logout may finish without
/// another review, so the two cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GnomeSetupCheckRule {
    /// A safety-relevant prerequisite setup cannot provide: it must pass.
    MustPass,
    /// Must report `skip`: on GNOME the dedicated GNOME checks cover it, so
    /// any other state means this is not a GNOME-route report.
    MustSkip,
    /// Engine evidence that is absent before setup runs; it must not fail.
    MustNotFail,
    /// Setup itself fixes this link (registration, selection, starting
    /// IBus and the engine, the GNOME source) or only later typing can
    /// establish it; any state is acceptable before the finish.
    SetupResolves,
}

/// Every check a GNOME preflight report contains, with its rule. A report
/// missing one of these, or carrying an id not listed here, is incomplete
/// and always sends the user to the review.
pub const GNOME_SETUP_CHECKS: &[(&str, GnomeSetupCheckRule)] = &[
    ("tools", GnomeSetupCheckRule::MustPass),
    ("daemon", GnomeSetupCheckRule::SetupResolves),
    ("desktop", GnomeSetupCheckRule::MustSkip),
    ("gnome-session", GnomeSetupCheckRule::MustPass),
    (
        "gnome-source-registered",
        GnomeSetupCheckRule::SetupResolves,
    ),
    ("gnome-source-active", GnomeSetupCheckRule::SetupResolves),
    ("component", GnomeSetupCheckRule::SetupResolves),
    ("manifest-scope", GnomeSetupCheckRule::SetupResolves),
    ("manifest", GnomeSetupCheckRule::SetupResolves),
    ("registered", GnomeSetupCheckRule::SetupResolves),
    ("selected", GnomeSetupCheckRule::SetupResolves),
    ("consent", GnomeSetupCheckRule::SetupResolves),
    ("engine", GnomeSetupCheckRule::SetupResolves),
    ("daemon-identity", GnomeSetupCheckRule::SetupResolves),
    ("application-profiles", GnomeSetupCheckRule::SetupResolves),
    ("field-input", GnomeSetupCheckRule::SetupResolves),
    ("surrounding-text", GnomeSetupCheckRule::SetupResolves),
    ("config-generation", GnomeSetupCheckRule::MustNotFail),
    ("target-insertion", GnomeSetupCheckRule::SetupResolves),
];

/// Outcome of one check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IbusCheckState {
    Pass,
    /// Works, but needs attention (for example not selected yet).
    Warn,
    /// This link is broken; IBus expansion cannot work until it is fixed.
    Fail,
    /// Not applicable here, or not checked because an earlier link failed.
    Skip,
    /// The available evidence cannot establish this condition.
    #[default]
    Unknown,
}

impl IbusCheckState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Skip => "skip",
            Self::Unknown => "unknown",
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Pass => "✓",
            Self::Warn => "!",
            Self::Fail => "✗",
            Self::Skip => "·",
            Self::Unknown => "?",
        }
    }
}

/// Checks that observe recent fields rather than the route: whether keys
/// reached a normal field, whether it supplied surrounding text, and how the
/// last replacement ended. Their result depends on which application was
/// focused, so setup does not treat them as route failures.
pub const FIELD_OBSERVATION_CHECKS: [&str; 3] =
    ["field-input", "surrounding-text", "target-insertion"];

/// One link in the IBus route.
#[derive(Debug, Clone)]
pub struct IbusCheck {
    /// Stable identifier for JSON consumers.
    pub id: &'static str,
    pub title: &'static str,
    pub state: IbusCheckState,
    /// Stable support identifier for a GNOME input-method failure.
    pub problem_id: Option<&'static str>,
    pub detail: String,
    /// A command or action that fixes this link, when one is known. For
    /// people to read; programs use `remediation`.
    pub fix: Option<String>,
    /// The fix as typed data that front ends can act on, when there is one.
    /// Set where the check is made, never derived from `fix`.
    pub remediation: Option<IbusRemediation>,
}

/// A fix a front end can carry out or offer as an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum IbusRemediation {
    /// Install the distribution package that provides the `ibus` command.
    InstallPackage(IbusPackageInstall),
}

/// How the desktop routes input methods, which decides who starts IBus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IbusDesktop {
    KdeWayland,
    Gnome,
    OtherWayland,
    X11,
    Unknown,
}

impl IbusDesktop {
    pub fn label(self) -> &'static str {
        match self {
            Self::KdeWayland => "kde-wayland",
            Self::Gnome => "gnome",
            Self::OtherWayland => "other-wayland",
            Self::X11 => "x11",
            Self::Unknown => "unknown",
        }
    }

    pub fn detect() -> Self {
        let desktop = DesktopName::current();
        let wayland = env::var_os("WAYLAND_DISPLAY").is_some()
            || env::var("XDG_SESSION_TYPE").is_ok_and(|kind| kind == "wayland");
        if desktop == Some(DesktopName::Gnome) {
            Self::Gnome
        } else if wayland && desktop == Some(DesktopName::KdePlasma) {
            Self::KdeWayland
        } else if wayland {
            Self::OtherWayland
        } else if env::var_os("DISPLAY").is_some() {
            Self::X11
        } else {
            Self::Unknown
        }
    }
}

/// The result of [`diagnose`].
#[derive(Debug, Clone)]
pub struct IbusChainReport {
    pub desktop: IbusDesktop,
    pub checks: Vec<IbusCheck>,
    /// The engine's published activity, if any.
    pub activity: Option<IbusStatusReading>,
}

/// The separate conditions that "the IBus route works" is made of. Each
/// one is evidence for the next, but none implies the ones after it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct IbusReadiness {
    /// The configured engine and GNOME source are present and policy allows
    /// replacement. This does not prove a client has sent input.
    pub configuration: IbusCheckState,
    /// Live route and safe-field input evidence. Unknown is never success.
    pub operational: IbusCheckState,
    /// The component manifest is where the running IBus reads it.
    pub component_installed: bool,
    /// IBus' live registry lists the engine.
    pub registered: bool,
    /// An ibus-daemon is running for this user.
    pub ibus_running: bool,
    /// WayExpand is the active (global) input method.
    pub selected: bool,
    /// The engine process is running and publishing activity.
    pub engine_running: bool,
    /// At least one recent normal field delivered key events to the engine.
    /// IBus telemetry does not identify the application.
    pub text_received: bool,
    /// At least one recent normal field supplied nonempty surrounding text.
    /// This is the precondition for verified trigger replacement, not proof
    /// that an expansion was displayed by the application.
    pub replacement_context_received: bool,
    /// At least one replacement's output was emitted by IBus. This is not
    /// confirmation that the client applied it to its document.
    pub output_emitted_unverified: bool,
}

impl IbusReadiness {
    /// Stable names, in order, for display.
    pub fn stages(&self) -> [(&'static str, bool); 8] {
        [
            ("component_installed", self.component_installed),
            ("registered", self.registered),
            ("ibus_running", self.ibus_running),
            ("selected", self.selected),
            ("engine_running", self.engine_running),
            ("text_received", self.text_received),
            ("replacement_context", self.replacement_context_received),
            ("output_emitted_unverified", self.output_emitted_unverified),
        ]
    }
}

impl IbusChainReport {
    /// Each readiness condition on its own, from the checks and the engine's
    /// published activity.
    pub fn readiness(&self) -> IbusReadiness {
        let passed = |id: &str| {
            self.check(id)
                .is_some_and(|check| check.state == IbusCheckState::Pass)
        };
        let live = self.activity.as_ref().filter(|reading| reading.live);
        IbusReadiness {
            configuration: self.configuration_readiness(),
            operational: self.operational_readiness(),
            component_installed: passed("component") && passed("manifest"),
            registered: passed("registered"),
            ibus_running: passed("daemon"),
            selected: passed("selected"),
            engine_running: live.is_some(),
            text_received: passed("field-input"),
            replacement_context_received: passed("surrounding-text"),
            output_emitted_unverified: live
                .is_some_and(|reading| reading.status.totals.expansions > 0),
        }
    }

    /// True only when operational evidence is complete and successful.
    pub fn ready(&self) -> bool {
        self.operational_readiness() == IbusCheckState::Pass
    }

    /// Configuration can be complete while end-to-end operation is still
    /// unknown until a normal text field has sent input to the engine.
    pub fn configuration_readiness(&self) -> IbusCheckState {
        self.aggregate(&[
            "tools",
            "component",
            "manifest",
            "manifest-scope",
            "registered",
            "consent",
            "gnome-session",
            "gnome-source-registered",
        ])
    }

    pub fn operational_readiness(&self) -> IbusCheckState {
        let mut ids = vec![
            "daemon",
            "selected",
            "engine",
            "config-generation",
            "application-profiles",
            "gnome-source-active",
            "field-input",
            "surrounding-text",
            "target-insertion",
        ];
        // GNOME is verified by explicit session/source and field-input
        // evidence. Its desktop name alone is never a routing pass.
        if self.desktop != IbusDesktop::Gnome {
            ids.push("desktop");
        }
        if self.desktop == IbusDesktop::KdeWayland {
            ids.push("toolkit-environment");
            ids.push("desktop-shell-environment");
        }
        self.aggregate(&ids)
    }

    fn aggregate(&self, ids: &[&str]) -> IbusCheckState {
        let mut state = IbusCheckState::Pass;
        let mut found = false;
        for check in self.checks.iter().filter(|check| ids.contains(&check.id)) {
            found = true;
            state = match (state, check.state) {
                (_, IbusCheckState::Fail) | (IbusCheckState::Fail, _) => IbusCheckState::Fail,
                (_, IbusCheckState::Warn) | (IbusCheckState::Warn, _) => IbusCheckState::Warn,
                (_, IbusCheckState::Unknown) | (IbusCheckState::Unknown, _) => {
                    IbusCheckState::Unknown
                }
                (_, IbusCheckState::Skip) | (IbusCheckState::Skip, _) => IbusCheckState::Unknown,
                _ => IbusCheckState::Pass,
            };
        }
        if found {
            state
        } else {
            IbusCheckState::Unknown
        }
    }

    /// The first broken link, which is the one to fix first.
    pub fn first_failure(&self) -> Option<&IbusCheck> {
        self.checks
            .iter()
            .find(|check| check.state == IbusCheckState::Fail)
    }

    /// The first failed check about the route itself, ignoring the checks
    /// that describe whichever field was focused or typed in most recently
    /// ([`FIELD_OBSERVATION_CHECKS`]). Setup runs from a terminal or the
    /// settings window, which is then the focused field; it is not a target,
    /// and the first-run test checks a real text field explicitly.
    pub fn first_route_failure(&self) -> Option<&IbusCheck> {
        self.checks.iter().find(|check| {
            check.state == IbusCheckState::Fail && !FIELD_OBSERVATION_CHECKS.contains(&check.id)
        })
    }

    pub fn check(&self, id: &str) -> Option<&IbusCheck> {
        self.checks.iter().find(|check| check.id == id)
    }

    /// Whether any WayExpand IBus component or binary is present at all, so
    /// callers can stay quiet on systems that never installed it.
    pub fn installed_anywhere(&self) -> bool {
        self.check("tools")
            .is_some_and(|check| check.state != IbusCheckState::Fail)
            || self
                .check("component")
                .is_some_and(|check| check.state == IbusCheckState::Pass)
    }
}

/// A running ibus-daemon owned by this user.
#[derive(Debug, Clone)]
pub struct IbusDaemonProcess {
    pub pid: u32,
    /// The daemon's own environment; `None` when it cannot be read.
    environment: Option<Vec<(OsString, OsString)>>,
}

impl IbusDaemonProcess {
    pub fn find() -> Option<Self> {
        let uid = unsafe { libc::geteuid() };
        let entries = fs::read_dir("/proc").ok()?;
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let proc_dir = entry.path();
            if fs::metadata(&proc_dir).map(|m| m.uid()).ok() != Some(uid) {
                continue;
            }
            if fs::read_to_string(proc_dir.join("comm"))
                .is_ok_and(|comm| comm.trim() == "ibus-daemon")
            {
                return Some(Self {
                    pid,
                    environment: read_environment(&proc_dir.join("environ")),
                });
            }
        }
        None
    }

    fn var(&self, name: &str) -> Option<&OsStr> {
        self.environment.as_ref()?.iter().find_map(|(key, value)| {
            (key.as_os_str() == OsStr::new(name)).then_some(value.as_os_str())
        })
    }

    /// Component directories this daemon loads, and whether that answer
    /// came from its real environment.
    pub fn component_directories(&self) -> (Vec<PathBuf>, bool) {
        match &self.environment {
            Some(_) => (
                component_directories_for(self.var("IBUS_COMPONENT_PATH")),
                true,
            ),
            None => (
                component_directories_for(env::var_os("IBUS_COMPONENT_PATH").as_deref()),
                false,
            ),
        }
    }

    fn path(&self) -> Option<OsString> {
        match &self.environment {
            Some(_) => self.var("PATH").map(OsStr::to_os_string),
            None => env::var_os("PATH"),
        }
    }
}

fn read_environment(path: &Path) -> Option<Vec<(OsString, OsString)>> {
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    use std::io::Read;
    file.take(MAX_ENVIRON_BYTES).read_to_end(&mut bytes).ok()?;
    Some(
        bytes
            .split(|byte| *byte == 0)
            .filter_map(|entry| {
                let separator = entry.iter().position(|byte| *byte == b'=')?;
                Some((
                    OsStr::from_bytes(&entry[..separator]).to_os_string(),
                    OsStr::from_bytes(&entry[separator + 1..]).to_os_string(),
                ))
            })
            .collect(),
    )
}

/// Whether `pid` descends from a process named `ancestor` (for example
/// whether KWin started this ibus-daemon), looking a few levels up.
pub fn started_by(pid: u32, ancestor: &str) -> bool {
    let mut current = pid;
    for _ in 0..6 {
        let Ok(stat) = fs::read_to_string(format!("/proc/{current}/stat")) else {
            return false;
        };
        // Fields after the parenthesized command: state, then ppid.
        let Some(parent) = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|ppid| ppid.parse::<u32>().ok())
        else {
            return false;
        };
        if parent <= 1 {
            return false;
        }
        if fs::read_to_string(format!("/proc/{parent}/comm"))
            .is_ok_and(|comm| comm.trim() == ancestor)
        {
            return true;
        }
        current = parent;
    }
    false
}

/// Where setup should install the component so the running (or next)
/// ibus-daemon loads it: its first component directory.
pub fn component_install_directory() -> PathBuf {
    let directories = IbusDaemonProcess::find()
        .map(|daemon| daemon.component_directories().0)
        .unwrap_or_else(|| {
            component_directories_for(env::var_os("IBUS_COMPONENT_PATH").as_deref())
        });
    directories
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("/usr/share/ibus/component"))
}

/// A component manifest found on disk.
#[derive(Debug, Clone)]
pub struct IbusManifest {
    pub path: PathBuf,
    pub name: Option<String>,
    pub exec: Option<String>,
}

fn element(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(text[start..end].trim().to_owned())
}

impl IbusManifest {
    fn read(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
            return None;
        }
        let text = fs::read_to_string(path).ok()?;
        Some(Self {
            path: path.to_path_buf(),
            // The first <name> is the component's; engine names follow.
            name: element(&text, "name"),
            exec: element(&text, "exec"),
        })
    }

    /// Find a WayExpand manifest in `directories`, in IBus' search order.
    pub fn find_in(directories: &[PathBuf]) -> Option<Self> {
        directories.iter().find_map(|directory| {
            COMPONENT_FILE_NAMES
                .iter()
                .map(|name| directory.join(name))
                .find(|path| path.is_file())
                .and_then(|path| Self::read(&path))
        })
    }
}

/// A manifest in the per-user data directory, which ibus-daemon never reads.
pub fn ignored_user_manifest() -> Option<PathBuf> {
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))?;
    let directory = data_home.join("ibus/component");
    COMPONENT_FILE_NAMES
        .iter()
        .map(|name| directory.join(name))
        .find(|path| path.exists())
}

fn executable(path: &Path) -> bool {
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

fn resolve_exec(exec: &str, search_path: Option<&OsStr>) -> Option<PathBuf> {
    let program = exec.split_whitespace().next()?;
    let program = Path::new(program);
    if program.is_absolute() {
        return executable(program).then(|| program.to_path_buf());
    }
    env::split_paths(search_path?)
        .map(|directory| directory.join(program))
        .find(|candidate| executable(candidate))
}

fn shared_manifest_uses_user_home(
    manifest_path: &Path,
    resolved_exec: &Path,
    homes: &[PathBuf],
) -> bool {
    // A manifest in a shared IBus directory must not bind all desktop users
    // to an executable installed in one account's home directory. Ignore a
    // per-user manifest path; it is not a shared registration.
    !homes.iter().any(|home| manifest_path.starts_with(home))
        && homes.iter().any(|home| resolved_exec.starts_with(home))
}

fn trusted_shared_file_metadata(is_file: bool, uid: u32, mode: u32, executable: bool) -> bool {
    is_file && uid == 0 && (!executable || mode & 0o111 != 0) && mode & 0o022 == 0
}

fn shared_file_is_trusted(path: &Path, executable: bool) -> bool {
    let Ok(entry) = fs::symlink_metadata(path) else {
        return false;
    };
    let entry_is_regular = entry.file_type().is_file();
    let entry_is_symlink = entry.file_type().is_symlink();
    if entry.uid() != 0
        || (!entry_is_regular && !entry_is_symlink)
        || (entry_is_regular && entry.permissions().mode() & 0o022 != 0)
    {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    if !trusted_root_directory_chain(parent) {
        return false;
    }
    let Ok(path) = fs::canonicalize(path) else {
        return false;
    };
    let Ok(metadata) = fs::metadata(&path) else {
        return false;
    };
    if !trusted_shared_file_metadata(
        metadata.is_file(),
        metadata.uid(),
        metadata.permissions().mode(),
        executable,
    ) {
        return false;
    }
    path.parent().is_some_and(trusted_root_directory_chain)
}

fn trusted_root_directory_chain(path: &Path) -> bool {
    let Ok(path) = fs::canonicalize(path) else {
        return false;
    };
    std::iter::successors(Some(path.as_path()), |directory| directory.parent()).all(|directory| {
        fs::metadata(directory).is_ok_and(|metadata| {
            metadata.is_dir()
                && metadata.uid() == 0
                && root_directory_mode_is_trusted(metadata.permissions().mode(), metadata.gid())
        })
    })
}

/// Below this, a group is a distribution-managed system group (Debian's
/// `staff` is 50), whose membership only an administrator grants.
const FIRST_REGULAR_GID: u32 = 1000;

/// A root-owned ancestor must not be world-writable. Group write is accepted
/// only for a system group, so Debian's `/usr/local` (`root:staff 2775`)
/// remains trusted while a directory writable by an ordinary user group does
/// not.
fn root_directory_mode_is_trusted(mode: u32, gid: u32) -> bool {
    mode & 0o002 == 0 && (mode & 0o020 == 0 || gid < FIRST_REGULAR_GID)
}

fn known_user_homes() -> Vec<PathBuf> {
    const MAX_PASSWD_BYTES: u64 = 1024 * 1024;
    let mut homes = Vec::new();
    if let Ok(metadata) = fs::metadata("/etc/passwd") {
        if metadata.is_file() && metadata.len() <= MAX_PASSWD_BYTES {
            if let Ok(contents) = fs::read_to_string("/etc/passwd") {
                homes.extend(contents.lines().take(4096).filter_map(|line| {
                    let mut fields = line.split(':');
                    let _name = fields.next()?;
                    let _password = fields.next()?;
                    let _uid = fields.next()?;
                    let _gid = fields.next()?;
                    let _gecos = fields.next()?;
                    let home = PathBuf::from(fields.next()?);
                    (home.is_absolute() && home != Path::new("/") && home.is_dir()).then_some(home)
                }));
            }
        }
    }
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        homes.push(home);
    }
    homes = homes
        .into_iter()
        .map(|home| fs::canonicalize(&home).unwrap_or(home))
        .collect();
    homes.sort();
    homes.dedup();
    homes
}

/// Read KWin's configured input method (`[Wayland] InputMethod`).
pub fn kwin_input_method() -> Option<String> {
    let config_home = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    let text = fs::read_to_string(config_home.join("kwinrc")).ok()?;
    parse_kwin_input_method(&text)
}

fn parse_kwin_input_method(text: &str) -> Option<String> {
    let mut in_wayland = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_wayland = line == "[Wayland]";
        } else if in_wayland {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            // KConfig appends [$e] when a value uses environment expansion.
            // Compare the base key so an ordinary `InputMethod=` fixture and
            // KWin's persisted `InputMethod[$e]=...` form mean the same thing.
            let key = key.trim();
            if key.split_once('[').map_or(key, |(base, _)| base) == "InputMethod" {
                return Some(value.trim().to_owned());
            }
        }
    }
    None
}

/// Ask KWin whether its virtual-keyboard (input method) slot is running.
/// `None` when KWin does not answer within a second.
pub fn kwin_input_method_available() -> Option<bool> {
    // Dropping a timed-out receiver cannot cancel a blocking D-Bus call.
    // Route every probe through one shared worker with a one-item queue so a
    // stalled KWin service cannot accumulate one detached thread per probe.
    static PROBES: OnceLock<mpsc::SyncSender<mpsc::Sender<Option<bool>>>> = OnceLock::new();
    let worker = PROBES.get_or_init(|| {
        let (sender, requests) = mpsc::sync_channel::<mpsc::Sender<Option<bool>>>(1);
        if let Err(error) = thread::Builder::new()
            .name("wayexpand-kwin-im-probe".into())
            .spawn(move || {
                while let Ok(reply_to) = requests.recv() {
                    let answer = (|| -> zbus::Result<bool> {
                        let connection = zbus::blocking::Connection::session()?;
                        let reply = connection.call_method(
                            Some("org.kde.KWin"),
                            "/VirtualKeyboard",
                            Some("org.freedesktop.DBus.Properties"),
                            "Get",
                            &("org.kde.kwin.VirtualKeyboard", "available"),
                        )?;
                        let value: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
                        bool::try_from(value).map_err(zbus::Error::from)
                    })();
                    let _ = reply_to.send(answer.ok());
                }
            })
        {
            tracing::warn!("could not start bounded KWin probe worker: {error}");
        }
        sender
    });
    let (sender, receiver) = mpsc::channel();
    if worker.try_send(sender).is_err() {
        return None;
    }
    receiver.recv_timeout(Duration::from_secs(1)).ok().flatten()
}

/// Whether the user's configuration lets IBus replace triggers.
fn replacement_consent_check() -> IbusCheck {
    const TITLE: &str = "Replacements are allowed";
    let path = wayexpand_core::default_config_path();
    // `compatibility_mode` is resolved across layers, so judge it from the
    // library the engine serves, not the primary file alone.
    match wayexpand_core::EffectiveLibrary::load(&path).map(|library| library.config) {
        Ok(config) if config.settings.compatibility_mode == wayexpand_core::CompatibilityMode::Off => check(
            "consent",
            TITLE,
            IbusCheckState::Fail,
            "compatibility_mode is \"off\", so every IBus replacement is refused (IBus deletes the verified trigger and inserts the snippet as two steps)",
            Some("run `wayexpand setup --backend ibus` and accept, or set compatibility_mode = \"tracked-focus\" under [settings] (Settings > Engine in wayexpand-gui)".into()),
        ),
        Ok(config) => check(
            "consent",
            TITLE,
            IbusCheckState::Pass,
            format!("compatibility_mode is \"{}\"", config.settings.compatibility_mode.as_str()),
            None,
        ),
        Err(error) => check(
            "consent",
            TITLE,
            IbusCheckState::Warn,
            // The engine serves nothing it cannot load, so a layer failure
            // is reported, never replaced by the primary file's setting.
            format!("could not load the library served from {}: {}", path.display(), error.safe_summary()),
            Some("run `wayexpand validate --fleet`".into()),
        ),
    }
}

fn check(
    id: &'static str,
    title: &'static str,
    state: IbusCheckState,
    detail: impl Into<String>,
    fix: Option<String>,
) -> IbusCheck {
    IbusCheck {
        id,
        title,
        state,
        problem_id: (state != IbusCheckState::Pass && id == "gnome-session")
            .then_some("WX-GNOME-SESSION-001")
            .or_else(|| {
                (state != IbusCheckState::Pass && id == "gnome-source-registered")
                    .then_some("WX-GNOME-IM-001")
            })
            .or_else(|| {
                (state != IbusCheckState::Pass && id == "gnome-source-active")
                    .then_some("WX-GNOME-IM-002")
            })
            .or_else(|| {
                (state == IbusCheckState::Fail
                    && matches!(id, "component" | "manifest" | "registered" | "tools"))
                .then_some("WX-IBUS-001")
            })
            .or_else(|| {
                (state != IbusCheckState::Pass && id == "manifest-scope")
                    .then_some("WX-IBUS-MULTIUSER-001")
            })
            .or_else(|| {
                (state == IbusCheckState::Fail && id == "selected").then_some("WX-IBUS-002")
            })
            .or_else(|| (state == IbusCheckState::Fail && id == "daemon").then_some("WX-IBUS-004"))
            .or_else(|| {
                // A failure pauses matching for whole applications (or every
                // field), so doctor must count it; a field whose application
                // was not identified is a warning about that field only.
                (state == IbusCheckState::Fail && id == "application-profiles")
                    .then_some("WX-IBUS-PROFILES-001")
            })
            .or_else(|| {
                (state != IbusCheckState::Pass && id == "field-input").then_some("WX-IBUS-003")
            })
            .or_else(|| {
                (state == IbusCheckState::Fail && id == "surrounding-text").then_some("WX-IBUS-008")
            })
            .or(match (id, state) {
                ("target-insertion", IbusCheckState::Fail) => Some("WX-IBUS-005"),
                ("target-insertion", IbusCheckState::Warn) => Some("WX-IBUS-006"),
                ("target-insertion", IbusCheckState::Unknown) => Some("WX-IBUS-007"),
                _ => None,
            })
            .or_else(|| {
                (state != IbusCheckState::Pass
                    && matches!(id, "toolkit-environment" | "desktop-shell-environment"))
                .then_some("WX-IBUS-TOOLKIT-001")
            })
            .or_else(|| {
                (state == IbusCheckState::Fail && id == "consent").then_some("WX-POLICY-001")
            }),
        detail: detail.into(),
        fix,
        remediation: None,
    }
}

/// Return a copyable package-manager command only when `/etc/os-release`
/// identifies a supported package family. Unknown distributions keep the
/// generic guidance instead of receiving a potentially wrong command.
fn ibus_package_install_command(os_release: &str) -> Option<&'static str> {
    let mut ids = Vec::new();
    for line in os_release.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key != "ID" && key != "ID_LIKE" {
            continue;
        }
        let value = value.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
        ids.extend(value.split_ascii_whitespace().map(str::to_owned));
    }

    if ids.iter().any(|id| {
        matches!(
            id.as_str(),
            "debian" | "ubuntu" | "linuxmint" | "pop" | "elementary"
        )
    }) {
        Some("sudo apt install ibus")
    } else if ids.iter().any(|id| {
        matches!(
            id.as_str(),
            "fedora" | "rhel" | "centos" | "rocky" | "almalinux" | "ol"
        )
    }) {
        Some("sudo dnf install ibus")
    } else if ids
        .iter()
        .any(|id| matches!(id.as_str(), "arch" | "manjaro" | "endeavouros"))
    {
        Some("sudo pacman -S ibus")
    } else if ids
        .iter()
        .any(|id| id.starts_with("opensuse") || matches!(id.as_str(), "suse" | "sles"))
    {
        Some("sudo zypper install ibus")
    } else {
        None
    }
}

/// A package installation that provides the missing `ibus` command, for
/// front ends that offer it as an action instead of reading the `fix` text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IbusPackageInstall {
    /// `apt`, `dnf`, `pacman` or `zypper`.
    pub manager: &'static str,
    /// The distribution package name.
    pub package: &'static str,
    /// The exact command line, for an advanced copy-and-paste fallback.
    pub command: &'static str,
}

fn ibus_package_install(os_release: &str) -> Option<IbusPackageInstall> {
    let command = ibus_package_install_command(os_release)?;
    let manager = command.split_ascii_whitespace().nth(1)?;
    Some(IbusPackageInstall {
        manager,
        package: "ibus",
        command,
    })
}

fn system_ibus_package_install() -> Option<IbusPackageInstall> {
    fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|contents| ibus_package_install(&contents))
}

/// A distribution-aware package installation instruction for a missing IBus
/// dependency. Shared with setup so direct setup failures and diagnostics give
/// the same next step.
pub fn missing_ibus_package_fix() -> String {
    missing_ibus_package_fix_for(system_ibus_package_install())
}

fn missing_ibus_package_fix_for(install: Option<IbusPackageInstall>) -> String {
    match install {
        Some(install) => format!("Install IBus with: `{}`.", install.command),
        None => "Install the `ibus` package with your distribution's package manager.".into(),
    }
}

/// The failed `tools` check for a missing `ibus` command, carrying the
/// package installation as a typed remediation when the distribution is
/// recognized.
fn missing_ibus_tools_check(install: Option<IbusPackageInstall>) -> IbusCheck {
    IbusCheck {
        remediation: install.map(IbusRemediation::InstallPackage),
        ..check(
            "tools",
            "IBus and the WayExpand engine are installed",
            IbusCheckState::Fail,
            "the `ibus` command is not installed",
            Some(missing_ibus_package_fix_for(install)),
        )
    }
}

/// The package installation that fixes `check`, read from its typed
/// remediation. Front ends use this (or the `install_package` JSON field)
/// rather than parsing the human-readable `fix`.
pub fn ibus_package_install_for(check: &IbusCheck) -> Option<IbusPackageInstall> {
    check
        .remediation
        .map(|IbusRemediation::InstallPackage(install)| install)
}

/// WX-1229-02: whether each application gets the profile assigned to it.
/// Profile names and application IDs are not reported.
fn application_profiles_check(live: Option<&IbusStatusReading>) -> IbusCheck {
    const ID: &str = "application-profiles";
    const TITLE: &str = "Applications get their assigned snippet profiles";
    let Some(reading) = live else {
        return skipped(ID, TITLE, "the engine is not running");
    };
    let Some(profiles) = reading.status.application_profiles.as_ref() else {
        return check(
            ID,
            TITLE,
            IbusCheckState::Unknown,
            "this engine build does not apply application profiles; assigned applications get the primary library",
            Some("refresh the engine with `wayexpand setup --backend ibus`".into()),
        );
    };
    if let Some(error) = &profiles.assignments_error {
        let kept = !profiles.assignments_unavailable;
        // A kept assignment can still name a profile that no longer loads;
        // that is a failure of its own and is not hidden by the warning.
        let broken = kept && profiles.profiles_failed > 0;
        return check(
            ID,
            TITLE,
            if kept && !broken {
                IbusCheckState::Warn
            } else {
                IbusCheckState::Fail
            },
            if broken {
                format!(
                    "the profile assignment file was rejected ({error}); the last valid assignments stay in use, but {} assigned profile(s) could not be loaded and their applications do not expand until fixed",
                    profiles.profiles_failed
                )
            } else if kept {
                format!("the profile assignment file was rejected ({error}); the last valid assignments stay in use")
            } else {
                format!("the profile assignment file was rejected ({error}); no field expands until it is fixed")
            },
            Some(if broken {
                "run `wayexpand profile reset-assignments` (it names the permission repair, or moves an unusable file aside and keeps it), then run `wayexpand profile list` and fix or reassign the broken profile".into()
            } else {
                "run `wayexpand profile reset-assignments`: it names the permission repair, or moves an unusable file aside (it is kept) and starts with no assignments".into()
            }),
        );
    }
    if profiles.sources_unsettled {
        return check(
            ID,
            TITLE,
            IbusCheckState::Fail,
            "the profile files kept changing while the engine loaded them, so no field expands until they settle; the engine retries every second",
            Some("finish saving profile changes; if this persists, check what keeps rewriting files under profiles/".into()),
        );
    }
    if profiles.assigned_applications == 0 {
        return check(
            ID,
            TITLE,
            IbusCheckState::Pass,
            "no application has an assigned profile; every field uses the primary library",
            None,
        );
    }
    if profiles.profiles_failed > 0 {
        return check(
            ID,
            TITLE,
            IbusCheckState::Fail,
            format!(
                "{} assigned profile(s) could not be loaded; their applications do not expand until fixed",
                profiles.profiles_failed
            ),
            Some("run `wayexpand profile list`, then fix or reassign the broken profile".into()),
        );
    }
    let unknown =
        reading.status.recent_fields.last().is_some_and(|field| {
            field.profile_pause.as_deref() == Some("paused-unknown-application")
        });
    if unknown {
        return check(
            ID,
            TITLE,
            IbusCheckState::Warn,
            "profiles are assigned, but the latest field's application could not be identified, so matching paused there; automatic application-profile selection needs this desktop's window tracking",
            Some("run `wayexpand doctor` to check window tracking".into()),
        );
    }
    check(
        ID,
        TITLE,
        IbusCheckState::Pass,
        format!(
            "{} application(s) assigned; {} profile(s) loaded and served to their applications",
            profiles.assigned_applications, profiles.profiles_loaded
        ),
        None,
    )
}

/// Live ibus-daemon processes owned by this user.
fn user_ibus_daemon_pids() -> Vec<u32> {
    let uid = unsafe { libc::geteuid() };
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut pids: Vec<u32> = entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
            let proc_dir = entry.path();
            (fs::metadata(&proc_dir).ok()?.uid() == uid
                && fs::read_to_string(proc_dir.join("comm")).ok()?.trim() == "ibus-daemon")
                .then_some(pid)
        })
        .collect();
    pids.sort_unstable();
    pids
}

/// The daemon PIDs named by this session's IBus bus address files: the ones
/// for `WAYLAND_DISPLAY` and for the X display number, which is where IBus
/// clients and the `ibus` command look. Address files of other displays
/// (old test sessions, for example) are ignored.
fn bus_address_daemon_pids() -> Vec<u32> {
    let Some(config_home) = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    else {
        return Vec::new();
    };
    let mut suffixes = Vec::new();
    if let Some(wayland) = env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|value| !value.is_empty())
    {
        suffixes.push(format!("-unix-{wayland}"));
    }
    if let Some(number) = env::var("DISPLAY").ok().and_then(|display| {
        let number = display.rsplit(':').next()?.split('.').next()?.to_owned();
        (!number.is_empty()).then_some(number)
    }) {
        suffixes.push(format!("-unix-{number}"));
    }
    let Ok(entries) = fs::read_dir(config_home.join("ibus/bus")) else {
        return Vec::new();
    };
    // IBus names the file `<machine-id>-unix-<display>`; a file copied from
    // another machine (a synced home directory) is not this session's.
    let machine_id = local_machine_id();
    let mut pids: Vec<u32> = entries
        .flatten()
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                address_file_is_this_sessions(name, machine_id.as_deref(), &suffixes)
            })
        })
        .filter_map(|entry| {
            let text = fs::read_to_string(entry.path()).ok()?;
            text.lines()
                .find_map(|line| line.strip_prefix("IBUS_DAEMON_PID="))
                .and_then(|pid| pid.trim().parse().ok())
        })
        .collect();
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// The D-Bus machine ID, read where IBus reads it.
fn local_machine_id() -> Option<String> {
    ["/var/lib/dbus/machine-id", "/etc/machine-id"]
        .iter()
        .find_map(|path| {
            let id = fs::read_to_string(path).ok()?.trim().to_owned();
            (!id.is_empty()).then_some(id)
        })
}

/// Whether a bus address file name belongs to this machine and one of this
/// session's displays. Without a readable machine ID only the display is
/// checked.
fn address_file_is_this_sessions(
    name: &str,
    machine_id: Option<&str>,
    suffixes: &[String],
) -> bool {
    suffixes.iter().any(|suffix| match machine_id {
        Some(id) => name
            .strip_prefix(id)
            .is_some_and(|rest| rest == suffix.as_str()),
        None => name.ends_with(suffix.as_str()),
    })
}

/// WX-1229-01: whether the daemon the engine's connection reaches is the
/// one this session's bus address names. GNOME can leave two daemons
/// running (its --xim replacement starts before the first has published an
/// address, and neither replaces the other); the desktop's input method and
/// the engine then use one while the address file, which X11 clients and
/// the `ibus` command read, names the other. `engine` is the live engine's
/// (connected daemon, launcher), if it is running.
fn daemon_identity_check(
    engine: Option<(Option<u32>, Option<u32>)>,
    address_pids: &[u32],
    running_pids: &[u32],
) -> IbusCheck {
    const ID: &str = "daemon-identity";
    const TITLE: &str = "The engine is connected to this session's IBus daemon";
    const NO_KILL: &str = "log out and back in so the desktop starts a single ibus-daemon; WayExpand never stops IBus processes itself";
    let Some((connected, launcher)) = engine else {
        return skipped(ID, TITLE, "the engine is not running");
    };
    let Some(connected) = connected else {
        return check(
            ID,
            TITLE,
            IbusCheckState::Unknown,
            "this engine build does not report which ibus-daemon it is connected to",
            Some("refresh the engine with `wayexpand setup --backend ibus`".into()),
        );
    };
    let others = running_pids.iter().filter(|pid| **pid != connected).count();
    // Only a live ibus-daemon of this user counts as the launcher: an engine
    // started by hand from a shell has the shell as its parent, which says
    // nothing about the daemons, and the address checks below still apply.
    let launcher = launcher.filter(|launcher| running_pids.contains(launcher));
    if launcher.is_some_and(|launcher| launcher != connected) {
        return check(
            ID,
            TITLE,
            IbusCheckState::Warn,
            format!(
                "the engine is connected to ibus-daemon pid {connected}, but pid {} launched it; the daemon that started it may be waiting for an engine that never registered there",
                launcher.unwrap_or_default()
            ),
            Some(NO_KILL.into()),
        );
    }
    let live_address: Vec<u32> = address_pids
        .iter()
        .copied()
        .filter(|pid| running_pids.contains(pid))
        .collect();
    // Each display has its own address file, so a stale one (the X display's,
    // say) misleads its clients even when another file is current.
    if let Some(stale) = address_pids.iter().find(|pid| !running_pids.contains(pid)) {
        return check(
            ID,
            TITLE,
            IbusCheckState::Warn,
            format!(
                "a bus address file names ibus-daemon pid {stale}, which is not running (a stale address); the engine is connected to pid {connected}, and clients that read that address cannot reach it"
            ),
            Some(NO_KILL.into()),
        );
    }
    if let Some(named) = live_address.iter().find(|pid| **pid != connected) {
        return check(
            ID,
            TITLE,
            IbusCheckState::Warn,
            format!(
                "{} ibus-daemons are running: the bus address file names pid {named}, but the engine is connected to pid {connected}, which the desktop's input method uses; X11 applications and the `ibus` command reach pid {named} instead",
                running_pids.len().max(2)
            ),
            Some(NO_KILL.into()),
        );
    }
    let detail = if live_address.is_empty() {
        format!("the engine is connected to ibus-daemon pid {connected}; no bus address file for this display was found")
    } else {
        format!("the engine is connected to ibus-daemon pid {connected}, which this session's bus address names")
    };
    check(
        ID,
        TITLE,
        IbusCheckState::Pass,
        if others > 0 {
            format!("{detail}; {others} other ibus-daemon(s) of this user are running")
        } else {
            detail
        },
        None,
    )
}

fn skipped(id: &'static str, title: &'static str, because: &str) -> IbusCheck {
    check(
        id,
        title,
        IbusCheckState::Skip,
        format!("not checked: {because}"),
        None,
    )
}

/// Fix text for getting IBus started by the desktop.
fn start_ibus_fix(desktop: IbusDesktop) -> String {
    match desktop {
        IbusDesktop::KdeWayland => "System Settings → Keyboard → Virtual Keyboard → \"IBus Wayland\", or run `wayexpand setup --backend ibus`".into(),
        IbusDesktop::Gnome => "GNOME starts IBus itself; log out and back in, or run `ibus start`".into(),
        _ => "start IBus with `ibus start` (or your desktop's input-method settings)".into(),
    }
}

/// Run every check. Cheap enough for each `doctor` run: the slowest steps
/// are two bounded `ibus` calls and a one-second KWin probe.
pub fn diagnose() -> IbusChainReport {
    let desktop = IbusDesktop::detect();
    let mut checks = Vec::new();
    let activity = read_status();

    // 1. Programs.
    let ibus_cli = executable_in_path("ibus");
    let engine_binary = wayexpand_core::find_wayexpand_executable("wayexpand-ibus").is_some();
    checks.push(match (ibus_cli, engine_binary) {
        (true, true) => check(
            "tools",
            "IBus and the WayExpand engine are installed",
            IbusCheckState::Pass,
            "`ibus` is on PATH and the `wayexpand-ibus` engine is installed",
            None,
        ),
        (false, _) => missing_ibus_tools_check(system_ibus_package_install()),
        (true, false) => check(
            "tools",
            "IBus and the WayExpand engine are installed",
            IbusCheckState::Fail,
            "the `wayexpand-ibus` engine was not found beside this program, in the user installation, in /usr/bin or /usr/local/bin, or on PATH",
            Some("reinstall WayExpand".into()),
        ),
    });

    // 2. The daemon, as started by the desktop.
    let daemon = IbusDaemonProcess::find();
    checks.push(ibus_daemon_check(daemon.as_ref(), desktop));

    // 3. Desktop routing: who sends keys to IBus.
    checks.push(match desktop {
        IbusDesktop::KdeWayland => {
            let configured = kwin_input_method();
            let ibus_configured = configured
                .as_deref()
                .is_some_and(|value| value.to_ascii_lowercase().contains("ibus"));
            if !ibus_configured {
                kwin_unconfigured_input_method(configured.as_deref())
            } else {
                let crash = recent_ibus_wayland_segv();
                let recovered = crash.as_ref().is_some_and(|crash| {
                    input_observed_since(activity.as_ref(), crash.latest_unix)
                });
                let check = kwin_input_method_check(
                    kwin_input_method_available(),
                    ibus_wayland_helper_running(),
                    crash,
                );
                if recovered {
                    recovered_from_crash(check)
                } else {
                    check
                }
            }
        }
        IbusDesktop::Gnome => skipped(
            "desktop",
            "GNOME input-method routing",
            "reported by the dedicated GNOME session, source, and field-input checks below",
        ),
        IbusDesktop::OtherWayland => check("desktop", "The desktop sends input to IBus", IbusCheckState::Warn, "this compositor must route input methods to IBus; WayExpand cannot verify it", Some("use your compositor's input-method support for IBus (for example `ibus-daemon --panel disable` with input-method-v2), then run `wayexpand ibus watch`".into())),
        IbusDesktop::X11 => check("desktop", "Applications use IBus", IbusCheckState::Warn, "X11 applications reach IBus through GTK_IM_MODULE/QT_IM_MODULE/XMODIFIERS", Some("set GTK_IM_MODULE=ibus QT_IM_MODULE=ibus XMODIFIERS=@im=ibus for your session".into())),
        IbusDesktop::Unknown => check("desktop", "The desktop sends input to IBus", IbusCheckState::Skip, "no graphical session detected", None),
    });
    if desktop == IbusDesktop::KdeWayland {
        let activation_environment = bounded_command_output(
            "systemctl",
            &["--user", "show-environment"],
            Duration::from_secs(2),
        );
        checks.push(plasma_toolkit_environment_check(
            activation_environment.as_deref(),
        ));
        checks.push(plasma_shell_environment_check(plasma_shell_environments()));
    }

    // GNOME keeps a separate typed input-source list; IBus preload/selection
    // alone does not make the engine survive GNOME source switching.
    if desktop == IbusDesktop::Gnome {
        checks.push(gnome_session_check());
        let (registered, active) = gnome_input_source_checks();
        checks.push(registered);
        checks.push(active);
    }

    // 4. The component manifest, where *this daemon* reads components.
    let (directories, from_daemon) = daemon
        .as_ref()
        .map(IbusDaemonProcess::component_directories)
        .unwrap_or_else(|| {
            (
                component_directories_for(env::var_os("IBUS_COMPONENT_PATH").as_deref()),
                false,
            )
        });
    let shown = directories
        .iter()
        .map(|directory| directory.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let manifest = IbusManifest::find_in(&directories);
    let source = if from_daemon {
        "the running IBus reads"
    } else {
        "IBus reads by default"
    };
    checks.push(match &manifest {
        Some(found) => check("component", "IBus can find the WayExpand component", IbusCheckState::Pass, format!("{} (in a directory {source})", found.path.display()), None),
        None => {
            let ignored = ignored_user_manifest()
                .map(|path| format!("; {} exists but IBus never reads per-user component directories", path.display()))
                .unwrap_or_default();
            check("component", "IBus can find the WayExpand component", IbusCheckState::Fail, format!("no wayexpand.xml or wayexpand-ibus.xml in {shown} ({source}){ignored}"), Some("run `wayexpand setup --backend ibus` (installs it system-wide after an administrator prompt)".into()))
        }
    });

    // 5. A shared system manifest must not be tied to one user's executable.
    checks.push(match &manifest {
        None => skipped(
            "manifest-scope",
            "Shared IBus registration is multi-user safe",
            "no component found",
        ),
        Some(found) => {
            let exec = found.exec.as_deref().unwrap_or("");
            let search_path = daemon
                .as_ref()
                .and_then(IbusDaemonProcess::path)
                .or_else(|| env::var_os("PATH"));
            let resolved = resolve_exec(exec, search_path.as_deref());
            let homes = known_user_homes();
            let resolved_real = resolved
                .as_deref()
                .map(|path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
            match resolved_real.as_deref() {
                Some(program) => {
                    let user_scoped_manifest =
                        homes.iter().any(|home| found.path.starts_with(home));
                    let manifest_points_to_user_home =
                        shared_manifest_uses_user_home(&found.path, program, &homes);
                    let mut violations = Vec::new();
                    if manifest_points_to_user_home {
                        violations.push("its executable resolves into a user's home directory");
                    }
                    if !user_scoped_manifest && !shared_file_is_trusted(&found.path, false) {
                        violations.push(
                            "the shared manifest or one of its parent directories is not root-owned and protected from group/world writes",
                        );
                    }
                    if !user_scoped_manifest && !shared_file_is_trusted(program, true) {
                        violations.push(
                            "the shared executable or one of its parent directories is not root-owned and protected from group/world writes",
                        );
                    }
                    if !violations.is_empty() {
                        check(
                            "manifest-scope",
                            "Shared IBus registration is multi-user safe",
                            IbusCheckState::Fail,
                            format!("{} is a shared component, but {}", found.path.display(), violations.join("; ")),
                            Some("run `wayexpand setup --backend ibus --install-system-integration` to install the shared engine and manifest, or install WayExpand using the distribution package".into()),
                        )
                    } else if !homes.is_empty() {
                        check(
                            "manifest-scope",
                            "Shared IBus registration is multi-user safe",
                            IbusCheckState::Pass,
                            "the shared component manifest and executable are root-owned, protected from group/world writes, and do not resolve into a user's home directory",
                            None,
                        )
                    } else {
                        check(
                            "manifest-scope",
                            "Shared IBus registration is multi-user safe",
                            IbusCheckState::Unknown,
                            "the current user-home inventory could not be established",
                            Some("run `wayexpand doctor --gnome` with a readable /etc/passwd and valid HOME environment".into()),
                        )
                    }
                }
                None => check(
                    "manifest-scope",
                    "Shared IBus registration is multi-user safe",
                    IbusCheckState::Unknown,
                    "the IBus executable or current home directory could not be resolved",
                    Some("run `wayexpand doctor --gnome` after restoring the IBus engine executable and HOME environment".into()),
                ),
            }
        }
    });

    // 6. The manifest describes this engine.
    checks.push(match &manifest {
        None => skipped("manifest", "The component matches this engine", "no component found"),
        Some(found) => {
            let name_ok = found.name.as_deref() == Some(BUS_NAME);
            let exec = found.exec.as_deref().unwrap_or("");
            let search_path = daemon.as_ref().and_then(IbusDaemonProcess::path).or_else(|| env::var_os("PATH"));
            let resolved = resolve_exec(exec, search_path.as_deref());
            match (name_ok, &resolved) {
                (true, Some(program)) => check("manifest", "The component matches this engine", IbusCheckState::Pass, format!("{BUS_NAME}, runs {}", program.display()), None),
                (false, _) => check("manifest", "The component matches this engine", IbusCheckState::Fail, format!("the component is named {:?} but the engine registers {BUS_NAME}; IBus would time out selecting it", found.name.as_deref().unwrap_or("")), Some("reinstall the component with `wayexpand setup --backend ibus`".into())),
                (true, None) => check("manifest", "The component matches this engine", IbusCheckState::Fail, format!("IBus cannot run {exec:?}: not found on the daemon's PATH"), Some("run `wayexpand setup --backend ibus`, which writes an absolute engine path".into())),
            }
        }
    });

    // 6. The live registry.
    checks.push(if daemon.is_none() {
        skipped(
            "registered",
            "IBus has loaded the engine",
            "IBus is not running",
        )
    } else if !ibus_cli {
        skipped(
            "registered",
            "IBus has loaded the engine",
            "the `ibus` command is missing",
        )
    } else if ibus_registry_contains_engine() {
        check(
            "registered",
            "IBus has loaded the engine",
            IbusCheckState::Pass,
            format!("`ibus list-engine` lists {ENGINE_NAME}"),
            None,
        )
    } else {
        check(
            "registered",
            "IBus has loaded the engine",
            IbusCheckState::Fail,
            format!("`ibus list-engine` does not list {ENGINE_NAME}"),
            Some(if manifest.is_some() {
                "restart IBus so it reloads components: `wayexpand ibus restart`".into()
            } else {
                "install the component first (see above)".into()
            }),
        )
    });

    // 7. Selected as the active input method.
    let registered = checks
        .last()
        .is_some_and(|last| last.state == IbusCheckState::Pass);
    checks.push(if !registered {
        skipped(
            "selected",
            "WayExpand is the active input method",
            "the engine is not registered",
        )
    } else if global_engine_selected() {
        check(
            "selected",
            "WayExpand is the active input method",
            IbusCheckState::Pass,
            "`ibus engine` reports wayexpand",
            None,
        )
    } else {
        check(
            "selected",
            "WayExpand is the active input method",
            IbusCheckState::Warn,
            "another IBus input method is active",
            Some("select WayExpand in the IBus menu, or run `ibus engine wayexpand`".into()),
        )
    });

    // 8. Consent for verified, non-atomic replacement. IBus deletes the
    // trigger and commits the replacement as two signals, so with the
    // default `compatibility_mode = "off"` every replacement is refused.
    checks.push(replacement_consent_check());

    // 9. The engine process itself.
    checks.push(match &activity {
        Some(reading) if reading.live => check(
            "engine",
            "The engine is running",
            IbusCheckState::Pass,
            format!(
                "pid {}, {} engine object(s), {} replacement signal emission(s), target result unverified",
                reading.status.pid, reading.status.engines, reading.status.totals.expansions
            ),
            None,
        ),
        _ if !registered => skipped(
            "engine",
            "The engine is running",
            "the engine is not registered",
        ),
        _ => check(
            "engine",
            "The engine is running",
            IbusCheckState::Warn,
            "IBus has not started the engine (it starts when WayExpand is selected)",
            Some("`ibus engine wayexpand`".into()),
        ),
    });

    checks.push(daemon_identity_check(
        activity
            .as_ref()
            .filter(|reading| reading.live)
            .map(|reading| (reading.status.ibus_daemon_pid, reading.status.parent_pid)),
        &bus_address_daemon_pids(),
        &user_ibus_daemon_pids(),
    ));
    checks.push(application_profiles_check(
        activity.as_ref().filter(|reading| reading.live),
    ));
    checks.push(field_input_check(activity.as_ref()));
    checks.push(surrounding_text_check(activity.as_ref()));
    checks.push(config_generation_check(activity.as_ref()));
    checks.push(target_insertion_check(activity.as_ref()));

    IbusChainReport {
        desktop,
        checks,
        activity,
    }
}

fn config_generation_check(activity: Option<&IbusStatusReading>) -> IbusCheck {
    let Some(reading) = activity.filter(|reading| reading.live) else {
        return check(
            "config-generation",
            "IBus contexts use one configuration generation",
            IbusCheckState::Skip,
            "the live IBus engine has not published configuration-generation diagnostics",
            None,
        );
    };
    let status = &reading.status;
    if !status.config_generation_diagnostics_available {
        return check(
            "config-generation",
            "IBus contexts use one configuration generation",
            IbusCheckState::Unknown,
            "the running IBus engine predates configuration-generation diagnostics",
            Some("restart the WayExpand IBus engine from the desktop input-source controls, then rerun `wayexpand ibus status`".into()),
        );
    }
    if status.config_active_path.is_none() {
        let mut result = check(
            "config-generation",
            "IBus contexts use one configuration generation",
            IbusCheckState::Unknown,
            "the live IBus engine reports generation counters but has not reported which configuration path it loaded; the active configuration cannot be verified",
            Some("restart the WayExpand IBus engine from the desktop input-source controls, then rerun `wayexpand ibus status`; if the path remains unknown, open a text field once and check again".into()),
        );
        result.problem_id = Some("WX-IBUS-RELOAD-001");
        return result;
    }
    let expected_path = wayexpand_core::default_config_path();
    let expected_path_text = expected_path.to_string_lossy();
    let path_matches = status.config_active_path.as_deref() == Some(expected_path_text.as_ref());
    let detail = format!(
        "reload {:?}; active configuration {}, expected {}; effective generation {}, requested generation {}, {} context(s) out of date, {} failed attempt(s){}",
        status.config_reload_outcome,
        status.config_active_path.as_deref().unwrap_or("unknown"),
        expected_path.display(),
        status.config_generation,
        status.config_generation_requested,
        status.config_generation_mismatches,
        status.config_reload_failures,
        status
            .config_reload_error
            .as_deref()
            .map(|error| format!(", last error {error}"))
            .unwrap_or_default(),
    );
    let healthy = path_matches
        && status.config_generation == status.config_generation_requested
        && status.config_generation_mismatches == 0
        && status.config_reload_error.is_none();
    let mut result = check(
        "config-generation",
        "IBus contexts use one configuration generation",
        if healthy {
            IbusCheckState::Pass
        } else {
            IbusCheckState::Fail
        },
        detail,
        (!healthy).then(|| {
            "ensure the IBus engine uses the intended configuration path, restart WayExpand from the desktop input-source controls, then rerun `wayexpand ibus status`".into()
        }),
    );
    if !healthy {
        result.problem_id = Some("WX-IBUS-RELOAD-001");
    }
    result
}

/// Whether the live engine received field input after `since`: evidence
/// that KWin sends input to IBus again after an earlier helper crash.
fn input_observed_since(activity: Option<&IbusStatusReading>, since: Option<u64>) -> bool {
    let (Some(reading), Some(since)) = (activity.filter(|reading| reading.live), since) else {
        return false;
    };
    // Retained fields age out and may all be idle, so an engine session that
    // started after the crash and has received keys also counts: KWin is
    // delivering input to IBus again.
    (reading.status.started_unix > since && reading.status.totals.keys > 0)
        || reading
            .status
            .recent_fields
            .iter()
            .any(|field| field.keys > 0 && field.last_key_unix > since)
}

/// A helper that crashed, is running again, and has since delivered input
/// is working; the crash stays in the detail as history. Without this, one
/// crash kept the route "not ready" for the whole 7-day coredump window.
fn recovered_from_crash(mut check: IbusCheck) -> IbusCheck {
    if check.state == IbusCheckState::Warn && check.problem_id == Some("WX-KWIN-IBUS-002") {
        check.state = IbusCheckState::Pass;
        check.problem_id = None;
        check.fix = None;
        check.detail = format!(
            "{}; IBus has received field input since the crash, so the helper has recovered",
            check.detail
        );
    }
    check
}

fn kwin_input_method_check(
    available: Option<bool>,
    helper_running: bool,
    recent_helper_crash: Option<RecentIbusHelperCrash>,
) -> IbusCheck {
    match available {
        Some(true) if recent_helper_crash.is_some() => {
            kwin_input_method_crash(recent_helper_crash.unwrap(), helper_running)
        }
        Some(true) => check(
            "desktop",
            "KWin sends input to IBus",
            IbusCheckState::Pass,
            "KWin's Virtual Keyboard is IBus Wayland and running",
            None,
        ),
        Some(false) if recent_helper_crash.is_some() => {
            kwin_input_method_crash(recent_helper_crash.unwrap(), helper_running)
        }
        Some(false) => kwin_input_method_failure(
            "KWin reports that its configured IBus Wayland input method is not running",
        ),
        None if !helper_running && recent_helper_crash.is_some() => {
            kwin_input_method_crash(recent_helper_crash.unwrap(), false)
        }
        None if recent_helper_crash.is_some() => {
            kwin_input_method_crash(recent_helper_crash.unwrap(), true)
        }
        None if !helper_running => kwin_input_method_failure(
            "KWin is configured for IBus, but its IBus Wayland helper is not running and KWin's status interface could not be queried",
        ),
        None => {
            let mut result = check(
                "desktop",
                "KWin sends input to IBus",
                IbusCheckState::Unknown,
                "KWin is configured for IBus and the helper process exists, but KWin's live input-method state could not be queried",
                Some("open System Settings → Keyboard → Virtual Keyboard and confirm IBus Wayland is selected, then run `wayexpand ibus status --json` again".into()),
            );
            result.problem_id = Some("WX-KWIN-IBUS-001");
            result
        }
    }
}

fn kwin_unconfigured_input_method(configured: Option<&str>) -> IbusCheck {
    let detail = match configured {
        Some("") | None => {
            "KWin has no Virtual Keyboard (input method) configured, so Wayland apps never reach IBus"
        }
        Some(other) => return kwin_input_method_failure(format!(
            "KWin's Virtual Keyboard is {other}, not IBus"
        )),
    };
    kwin_input_method_failure(detail)
}

fn kwin_input_method_crash(crash: RecentIbusHelperCrash, helper_running: bool) -> IbusCheck {
    let age = crash
        .latest_unix
        .and_then(recent_crash_age)
        .map(|age| format!(", most recent about {age}"))
        .unwrap_or_default();
    let package = crash
        .package
        .as_deref()
        .map(|package| format!("; coredump package {package}"))
        .unwrap_or_default();
    let crash_count = if crash.crashes_seen == IBUS_COREDUMP_SAMPLE_LIMIT {
        format!("at least {} recent SIGSEGVs", crash.crashes_seen)
    } else if crash.crashes_seen == 1 {
        "1 recent SIGSEGV".into()
    } else {
        format!("{} recent SIGSEGVs", crash.crashes_seen)
    };
    let crash_signature = match crash.signature {
        IbusHelperCrashSignature::WaylandSurroundingTextAnchor => {
            "; latest stack matches the IBus Wayland surrounding-text anchor crash signature (g_utf8_pointer_to_offset)"
        }
        IbusHelperCrashSignature::Other | IbusHelperCrashSignature::Unknown => "",
    };
    let signature_guidance = if crash.signature
        == IbusHelperCrashSignature::WaylandSurroundingTextAnchor
    {
        " This resembles Fedora bug 2444787; check whether your distribution's IBus package includes the surrounding-text fix, and report the package version with the coredump if it recurs."
    } else {
        ""
    };
    let (state, helper_state, fix) = if helper_running {
        (
            IbusCheckState::Warn,
            "is running again, but has crashed recently",
            format!(
                "the IBus Wayland helper is running again. First test the affected text field with `wayexpand ibus watch --seconds 30` and a harmless trigger. If input still does not reach WayExpand, inspect `coredumpctl info {}` and check whether your distribution provides an IBus fix for this crash signature; log out of Plasma and back in only if input still fails after the helper recovers. If the crash recurs, report the backtrace and exact package version to your distribution or IBus maintainers.{signature_guidance}",
                crash.pid,
            ),
        )
    } else {
        (
            IbusCheckState::Fail,
            "is not running",
            format!(
                "inspect `coredumpctl info {}`, check whether your distribution provides an IBus fix for this crash signature, then select IBus Wayland in System Settings → Keyboard → Virtual Keyboard and log out of Plasma and back in. Rerun `wayexpand ibus status --json` and test a real application; if the crash recurs, report the backtrace and exact package version to your distribution or IBus maintainers.{signature_guidance}",
                crash.pid,
            ),
        )
    };
    let mut result = check(
        "desktop",
        "KWin sends input to IBus",
        state,
        format!(
            "coredumpctl recorded {crash_count} for ibus-ui-gtk3 in its bounded 7-day sample (latest PID {}{age}{package}); the IBus Wayland helper {helper_state}{crash_signature}",
            crash.pid,
        ),
        Some(fix),
    );
    result.problem_id = Some("WX-KWIN-IBUS-002");
    result
}

fn kwin_input_method_failure(detail: impl Into<String>) -> IbusCheck {
    let mut result = check(
        "desktop",
        "KWin sends input to IBus",
        IbusCheckState::Fail,
        detail,
        Some("Run `wayexpand setup --apply --backend ibus`: it selects IBus Wayland as KWin's Virtual Keyboard and waits for KWin to start it, without logging out. To do it by hand, select IBus Wayland in System Settings → Keyboard → Virtual Keyboard; if KWin still does not start it, log out of Plasma and back in. If KWin's IBus helper keeps crashing, update or repair the system IBus package and inspect `coredumpctl info ibus-ui-gtk3`.".into()),
    );
    result.problem_id = Some("WX-KWIN-IBUS-001");
    result
}

/// KWin launches this process to provide the Wayland input-method bridge.
/// An installed/selected IBus engine cannot receive native Wayland client
/// input while this bridge is absent.
fn ibus_wayland_helper_running() -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    let Some(uid) = fs::metadata("/proc/self")
        .ok()
        .map(|metadata| metadata.uid())
    else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            return false;
        };
        let proc_dir = PathBuf::from("/proc").join(pid.to_string());
        fs::metadata(&proc_dir).is_ok_and(|metadata| metadata.uid() == uid)
            && fs::read_to_string(proc_dir.join("comm"))
                .is_ok_and(|comm| comm.trim() == "ibus-ui-gtk3")
    })
}

#[derive(serde::Deserialize)]
struct CoredumpRecord {
    pid: u32,
    uid: u32,
    sig: u32,
    exe: String,
    #[serde(default)]
    time: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecentIbusHelperCrash {
    pid: u32,
    crashes_seen: usize,
    latest_unix: Option<u64>,
    signature: IbusHelperCrashSignature,
    package: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IbusHelperCrashSignature {
    Unknown,
    Other,
    WaylandSurroundingTextAnchor,
}

fn ibus_helper_crash_signature_from_info(info: &str) -> IbusHelperCrashSignature {
    if info.contains("g_utf8_pointer_to_offset")
        && (info.contains("wl_display_dispatch_queue_pending")
            || info.contains("libwayland-client.so"))
    {
        IbusHelperCrashSignature::WaylandSurroundingTextAnchor
    } else {
        IbusHelperCrashSignature::Other
    }
}

fn recent_ibus_helper_crash_details(pid: u32) -> (IbusHelperCrashSignature, Option<String>) {
    let pid = pid.to_string();
    let Some(info) = bounded_command_output(
        "coredumpctl",
        &["--no-pager", "info", pid.as_str()],
        Duration::from_secs(2),
    ) else {
        return (IbusHelperCrashSignature::Unknown, None);
    };
    (
        ibus_helper_crash_signature_from_info(&info),
        coredump_package_from_info(&info),
    )
}

fn coredump_package_from_info(info: &str) -> Option<String> {
    let package = info
        .lines()
        .find_map(|line| line.trim().strip_prefix("Package: "))?;
    let (name, version) = package.split_once('/')?;
    let valid_package_name = name == "ibus"
        || (name.starts_with("ibus-")
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')));
    let valid_version = !version.is_empty()
        && version.len() <= 128
        && version.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'~' | b':' | b'-' | b'_')
        });
    (valid_package_name && valid_version).then(|| package.to_owned())
}

fn recent_ibus_wayland_segv() -> Option<RecentIbusHelperCrash> {
    let uid = unsafe { libc::geteuid() };
    let uid_filter = coredump_uid_filter(uid);
    let result_limit = IBUS_COREDUMP_SAMPLE_LIMIT.to_string();
    let output = bounded_command_output(
        "coredumpctl",
        &[
            "--no-pager",
            "--json=short",
            "--since",
            "7 days ago",
            "--reverse",
            "-n",
            result_limit.as_str(),
            "list",
            "COREDUMP_COMM=ibus-ui-gtk3",
            uid_filter.as_str(),
        ],
        Duration::from_secs(2),
    )?;
    let mut crash = recent_ibus_wayland_segv_from_json(&output, uid)?;
    (crash.signature, crash.package) = recent_ibus_helper_crash_details(crash.pid);
    Some(crash)
}

fn coredump_uid_filter(uid: u32) -> String {
    format!("COREDUMP_UID={uid}")
}

fn recent_ibus_wayland_segv_from_json(
    output: &str,
    current_uid: u32,
) -> Option<RecentIbusHelperCrash> {
    let records: Vec<CoredumpRecord> = serde_json::from_str(output).ok()?;
    let matching = records
        .into_iter()
        .filter(|record| {
            record.uid == current_uid
                && record.sig == libc::SIGSEGV as u32
                && Path::new(&record.exe).file_name() == Some(OsStr::new("ibus-ui-gtk3"))
        })
        .collect::<Vec<_>>();
    let crashes_seen = matching.len();
    let (pid, time) = matching
        .iter()
        .max_by_key(|record| record.time.unwrap_or_default())
        .map(|record| (record.pid, record.time))?;
    Some(RecentIbusHelperCrash {
        pid,
        crashes_seen,
        latest_unix: time.map(|microseconds| microseconds / 1_000_000),
        signature: IbusHelperCrashSignature::Unknown,
        package: None,
    })
}

fn recent_crash_age(crashed_unix: u64) -> Option<String> {
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format_crash_age(Duration::from_secs(
        now_unix.saturating_sub(crashed_unix),
    )))
}

fn format_crash_age(age: Duration) -> String {
    let seconds = age.as_secs();
    if seconds < 60 {
        "less than a minute ago".into()
    } else if seconds < 3_600 {
        format!("{} minutes ago", seconds / 60)
    } else if seconds < 86_400 {
        format!("{} hours ago", seconds / 3_600)
    } else {
        format!("{} days ago", seconds / 86_400)
    }
}

/// The native KWin/IBus Wayland route must not be forced through the legacy
/// GTK/Qt IBus modules. They are useful for some X11 clients but conflict with
/// IBus's compositor-managed Wayland integration.
fn plasma_toolkit_environment_check(manager_environment: Option<&str>) -> IbusCheck {
    let Some(manager_environment) = manager_environment else {
        return check(
            "toolkit-environment",
            "Legacy GTK/Qt overrides do not conflict with IBus Wayland",
            IbusCheckState::Unknown,
            "the user activation environment could not be inspected",
            Some("run `systemctl --user unset-environment GTK_IM_MODULE QT_IM_MODULE`, remove those overrides from Plasma login files, log out and back in, then rerun `wayexpand ibus status --json`".into()),
        );
    };

    const FORBIDDEN: [&str; 2] = ["GTK_IM_MODULE", "QT_IM_MODULE"];
    let configured: Vec<_> = FORBIDDEN
        .iter()
        .filter_map(|name| {
            let actual = manager_environment
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='));
            actual
                .is_some_and(|value| !value.is_empty())
                .then_some(*name)
        })
        .collect();
    if configured.is_empty() {
        check(
            "toolkit-environment",
            "Legacy GTK/Qt overrides do not conflict with IBus Wayland",
            IbusCheckState::Pass,
            "the user activation environment does not force GTK_IM_MODULE or QT_IM_MODULE; native Wayland clients use KWin's input-method bridge",
            None,
        )
    } else {
        check(
            "toolkit-environment",
            "Legacy GTK/Qt overrides do not conflict with IBus Wayland",
            IbusCheckState::Warn,
            format!(
                "the user activation environment sets legacy Wayland input-method overrides: {}",
                configured.join(", ")
            ),
            Some("remove GTK_IM_MODULE and QT_IM_MODULE from Plasma login files, run `systemctl --user unset-environment GTK_IM_MODULE QT_IM_MODULE`, log out and back in, then rerun `wayexpand ibus status --json`".into()),
        )
    }
}

/// Check the running Plasma shell too: it can carry legacy overrides even
/// after the systemd manager environment has been corrected.
fn plasma_shell_environments() -> Option<Vec<Vec<(OsString, OsString)>>> {
    let uid = unsafe { libc::geteuid() };
    let processes = fs::read_dir("/proc").ok()?;
    let mut environments = Vec::new();
    for entry in processes.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let proc_dir = PathBuf::from("/proc").join(pid.to_string());
        if fs::metadata(&proc_dir).map(|metadata| metadata.uid()).ok() != Some(uid) {
            continue;
        }
        if !fs::read_to_string(proc_dir.join("comm")).is_ok_and(|comm| comm.trim() == "plasmashell")
        {
            continue;
        }
        environments.push(read_environment(&proc_dir.join("environ"))?);
    }
    Some(environments)
}

fn plasma_shell_environment_check(
    environments: Option<Vec<Vec<(OsString, OsString)>>>,
) -> IbusCheck {
    let Some(environments) = environments else {
        return check(
            "desktop-shell-environment",
            "Plasma shell does not force legacy IBus modules on Wayland",
            IbusCheckState::Unknown,
            "the current Plasma shell environment could not be inspected",
            Some("log out of Plasma and back in, then rerun `wayexpand ibus status --json`".into()),
        );
    };
    if environments.is_empty() {
        return check(
            "desktop-shell-environment",
            "Plasma shell does not force legacy IBus modules on Wayland",
            IbusCheckState::Unknown,
            "no running plasmashell process was found to inspect its input-method environment",
            Some("log out of Plasma and back in, then rerun `wayexpand ibus status --json`".into()),
        );
    }

    const FORBIDDEN: [&str; 2] = ["GTK_IM_MODULE", "QT_IM_MODULE"];
    let configured = FORBIDDEN
        .iter()
        .filter_map(|name| {
            environments
                .iter()
                .any(|environment| {
                    environment
                        .iter()
                        .any(|(key, value)| key == OsStr::new(name) && !value.is_empty())
                })
                .then_some(*name)
        })
        .collect::<Vec<_>>();
    if configured.is_empty() {
        check(
            "desktop-shell-environment",
            "Plasma shell does not force legacy IBus modules on Wayland",
            IbusCheckState::Pass,
            "the inspected Plasma shell process(es) do not force GTK_IM_MODULE or QT_IM_MODULE",
            None,
        )
    } else {
        check(
            "desktop-shell-environment",
            "Plasma shell does not force legacy IBus modules on Wayland",
            IbusCheckState::Warn,
            format!(
                "the running Plasma shell inherited legacy Wayland input-method overrides: {}",
                configured.join(", ")
            ),
            Some("remove GTK_IM_MODULE and QT_IM_MODULE from Plasma login files, log out of Plasma and back in, then rerun `wayexpand ibus status --json`".into()),
        )
    }
}

fn gnome_session_check() -> IbusCheck {
    let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let session_type = env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let wayland_display = env::var_os("WAYLAND_DISPLAY").is_some();
    gnome_session_check_from(
        &desktop,
        &session_type,
        wayland_display,
        gnome_shell_name_has_owner(),
        env::var_os("DISPLAY").is_some(),
    )
}

fn gnome_session_check_from(
    desktop: &str,
    session_type: &str,
    wayland_display: bool,
    shell_owner: Option<bool>,
    x11_display: bool,
) -> IbusCheck {
    let is_gnome = DesktopName::parse(desktop) == Some(DesktopName::Gnome);
    if is_gnome
        && session_type.eq_ignore_ascii_case("wayland")
        && wayland_display
        && shell_owner == Some(true)
    {
        check(
            "gnome-session",
            "GNOME Wayland session",
            IbusCheckState::Pass,
            "GNOME desktop and Wayland environment are present, and org.gnome.Shell owns its session-bus name",
            None,
        )
    } else if is_gnome
        && session_type.eq_ignore_ascii_case("wayland")
        && wayland_display
        && shell_owner == Some(false)
    {
        check(
            "gnome-session",
            "GNOME Wayland session",
            IbusCheckState::Fail,
            "GNOME Wayland environment is present, but org.gnome.Shell has no session-bus owner",
            Some("open a GNOME desktop session, then rerun `wayexpand ibus status`".into()),
        )
    } else if is_gnome
        && (session_type.eq_ignore_ascii_case("x11") || (!wayland_display && x11_display))
    {
        check(
            "gnome-session",
            "GNOME Wayland session",
            IbusCheckState::Warn,
            "GNOME is active, but the session is not identified as Wayland",
            None,
        )
    } else if is_gnome && session_type.eq_ignore_ascii_case("wayland") && wayland_display {
        check(
            "gnome-session",
            "GNOME Wayland session",
            IbusCheckState::Unknown,
            "the session environment looks like GNOME Wayland, but the GNOME Shell session-bus owner could not be verified",
            None,
        )
    } else {
        check(
            "gnome-session",
            "GNOME Wayland session",
            IbusCheckState::Unknown,
            "environment evidence is insufficient to confirm a GNOME Wayland session",
            None,
        )
    }
}

/// Query the live session bus without allowing a stalled bus to block doctor.
fn gnome_shell_name_has_owner() -> Option<bool> {
    session_bus_name_has_owner("org.gnome.Shell")
}

fn session_bus_name_has_owner(name: &str) -> Option<bool> {
    let response = bounded_command_output(
        "busctl",
        &[
            "--user",
            "--timeout=1s",
            "call",
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            "s",
            name,
        ],
        Duration::from_millis(1500),
    )?;
    match response.trim() {
        "b true" => Some(true),
        "b false" => Some(false),
        _ => None,
    }
}

fn ibus_daemon_check(daemon: Option<&IbusDaemonProcess>, desktop: IbusDesktop) -> IbusCheck {
    let responsive = daemon.and_then(|_| ibus_private_bus_responsive());
    ibus_daemon_check_from(daemon, responsive, desktop)
}

/// IBus owns a private D-Bus address. Checking `org.freedesktop.IBus` on the
/// desktop's general session bus is not reliable: a healthy IBus instance can
/// answer `ibus` clients on its own bus without owning that name on the
/// session bus. Probe the address reported by `ibus` itself and call Peer.Ping.
fn ibus_private_bus_responsive() -> Option<bool> {
    let address = bounded_command_output("ibus", &["address"], Duration::from_millis(500))?;
    let address = address.trim();
    if !address.starts_with("unix:") || address.len() > 4096 {
        return Some(false);
    }
    let response = bounded_command_output(
        "gdbus",
        &[
            "call",
            "--address",
            address,
            "--dest",
            "org.freedesktop.IBus",
            "--object-path",
            "/org/freedesktop/IBus",
            "--method",
            "org.freedesktop.DBus.Peer.Ping",
        ],
        Duration::from_millis(750),
    );
    match response {
        Some(response) => Some(response.trim() == "()"),
        // `gdbus` is optional even when IBus is installed. The IBus CLI uses
        // the same private bus, so a successful engine listing is a valid
        // fallback liveness probe without adding a runtime dependency.
        None => bounded_command_output(
            "ibus",
            &["list-engine", "--name-only"],
            Duration::from_millis(750),
        )
        .map(|engines| !engines.is_empty()),
    }
}

fn ibus_daemon_check_from(
    daemon: Option<&IbusDaemonProcess>,
    bus_owner: Option<bool>,
    desktop: IbusDesktop,
) -> IbusCheck {
    let Some(process) = daemon else {
        return check(
            "daemon",
            "IBus daemon responds on its private bus",
            IbusCheckState::Fail,
            "no ibus-daemon process is running for this user",
            Some(start_ibus_fix(desktop)),
        );
    };
    match bus_owner {
        Some(true) => check(
            "daemon",
            "IBus daemon responds on its private bus",
            IbusCheckState::Pass,
            format!(
                "ibus-daemon pid {} answered a D-Bus ping at the address reported by `ibus`",
                process.pid
            ),
            None,
        ),
        Some(false) => check(
            "daemon",
            "IBus daemon responds on its private bus",
            IbusCheckState::Fail,
            format!(
                "ibus-daemon pid {} is present, but the private IBus D-Bus did not answer",
                process.pid
            ),
            Some(start_ibus_fix(desktop)),
        ),
        None => check(
            "daemon",
            "IBus daemon responds on its private bus",
            IbusCheckState::Unknown,
            "the IBus process is present, but its private D-Bus address could not be checked",
            None,
        ),
    }
}

fn gnome_input_source_checks() -> (IbusCheck, IbusCheck) {
    let sources = gnome_setting("sources");
    let active = wayexpand_backend_gnome_window::active_input_source().ok();
    gnome_source_checks(
        sources.as_deref(),
        active
            .as_ref()
            .map(|(kind, id)| (kind.as_str(), id.as_str())),
    )
}

fn gnome_source_checks(
    sources_value: Option<&str>,
    active_source: Option<(&str, &str)>,
) -> (IbusCheck, IbusCheck) {
    let Some(raw_sources) = sources_value else {
        return (
            check(
                "gnome-source-registered",
                "WayExpand registered in GNOME",
                IbusCheckState::Unknown,
                "GNOME input-source settings could not be read",
                Some("wayexpand repair --gnome-input-source".into()),
            ),
            check(
                "gnome-source-active",
                "WayExpand selected in GNOME",
                IbusCheckState::Unknown,
                "active GNOME input source could not be verified",
                None,
            ),
        );
    };
    let sources = match crate::gnome_input_sources::parse_sources(raw_sources) {
        Ok(sources) => sources,
        Err(error) => {
            return (
                check(
                    "gnome-source-registered",
                    "WayExpand registered in GNOME",
                    IbusCheckState::Fail,
                    format!("GNOME returned an invalid input-source tuple array: {error}"),
                    Some("wayexpand repair --gnome-input-source".into()),
                ),
                check(
                    "gnome-source-active",
                    "WayExpand selected in GNOME",
                    IbusCheckState::Unknown,
                    "registration is invalid, so active selection cannot be verified",
                    None,
                ),
            );
        }
    };
    let Some(_) = crate::gnome_input_sources::wayexpand_index(&sources) else {
        return (
            check(
                "gnome-source-registered",
                "WayExpand registered in GNOME",
                IbusCheckState::Fail,
                "GNOME's source list does not contain ('ibus', 'wayexpand')",
                Some("wayexpand repair --gnome-input-source".into()),
            ),
            check(
                "gnome-source-active",
                "WayExpand selected in GNOME",
                IbusCheckState::Unknown,
                "WayExpand is not registered, so active selection cannot be verified",
                None,
            ),
        );
    };
    let registered = check(
        "gnome-source-registered",
        "WayExpand registered in GNOME",
        IbusCheckState::Pass,
        "GNOME's typed source list contains ('ibus', 'wayexpand')",
        None,
    );
    let active = match active_source {
        Some(("ibus", "wayexpand")) => check(
            "gnome-source-active",
            "WayExpand selected in GNOME",
            IbusCheckState::Pass,
            "GNOME Shell's live InputSourceManager reports WayExpand as the active source",
            None,
        ),
        Some(_) => check(
            "gnome-source-active",
            "WayExpand selected in GNOME",
            IbusCheckState::Warn,
            "GNOME Shell reports a different active input source",
            Some("select WayExpand from GNOME's input-source menu or run `wayexpand repair --gnome-input-source`".into()),
        ),
        None => check(
            "gnome-source-active",
            "WayExpand selected in GNOME",
            IbusCheckState::Unknown,
            "GNOME Shell's live input-source bridge is unavailable; install or enable the WayExpand GNOME Shell extension, then log out and back in if it was just updated",
            Some("run `wayexpand setup` to install or enable the GNOME Shell integration".into()),
        ),
    };
    (registered, active)
}

fn gnome_setting(key: &str) -> Option<String> {
    bounded_command_output(
        "gsettings",
        &["get", "org.gnome.desktop.input-sources", key],
        Duration::from_secs(1),
    )
}

fn bounded_command_output(program: &str, arguments: &[&str], timeout: Duration) -> Option<String> {
    const MAX_OUTPUT: u64 = 64 * 1024;
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_process_group(&mut command);
    let child = command.spawn().ok()?;
    let mut supervisor = ChildSupervisor::new(child);
    let mut stdout = supervisor.take_stdout()?;
    let reader = thread::spawn(move || {
        let mut output = Vec::new();
        let _ = (&mut stdout).take(MAX_OUTPUT + 1).read_to_end(&mut output);
        output
    });
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match supervisor.has_exited() {
            Ok(true) => break,
            Ok(false) if std::time::Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10))
            }
            _ => {
                supervisor.kill_group();
                let _ = supervisor.reap();
                return None;
            }
        }
    }
    supervisor.kill_group();
    let status = supervisor.reap().ok()?;
    let output = reader.join().ok()?;
    if !status.success() || output.len() as u64 > MAX_OUTPUT {
        return None;
    }
    String::from_utf8(output)
        .ok()
        .map(|value| value.trim().to_owned())
}

fn field_input_check(activity: Option<&IbusStatusReading>) -> IbusCheck {
    let Some(reading) = activity.filter(|reading| reading.live) else {
        return check(
            "field-input",
            "Normal-field input observed",
            IbusCheckState::Unknown,
            "no live IBus engine activity is available",
            Some("focus the target field, run `wayexpand ibus watch --seconds 30`, and type harmless text; only counters are recorded".into()),
        );
    };
    // `focused` describes whether the context is focused now, not whether it
    // was focused when its IBus key events arrived. The test client (and many
    // real applications) destroys or blurs its input context before status is
    // queried, so requiring current focus loses valid evidence of recent
    // input. Key events are delivered to the owning IBus context; this remains
    // aggregate activity evidence and does not identify the application.
    let normal_field_input = reading.status.recent_fields.iter().any(|field| {
        field.keys > 0 && field.content_type == crate::telemetry::IbusContentTypeState::Normal
    });
    if normal_field_input {
        check(
            "field-input",
            "Normal-field input observed",
            IbusCheckState::Pass,
            "at least one recent normal IBus field delivered key events to the engine; it may no longer be focused, and contents and application identity are not recorded, so this does not identify the current field or a particular browser",
            None,
        )
    } else {
        let detail = if reading.status.totals.keys > 0 {
            format!(
                "the engine has counted {} key event(s), but none of the retained recent fields establishes keyboard input in a normal field",
                reading.status.totals.keys
            )
        } else {
            "no key events have been observed in the retained recent fields".to_owned()
        };
        check(
            "field-input",
            "Normal-field input observed",
            IbusCheckState::Unknown,
            detail,
            Some("focus the target field, run `wayexpand ibus watch --seconds 30`, and type harmless text; increased key counters confirm input delivery only, not safe replacement".into()),
        )
    }
}

fn surrounding_text_check(activity: Option<&IbusStatusReading>) -> IbusCheck {
    let Some(reading) = activity.filter(|reading| reading.live) else {
        return check(
            "surrounding-text",
            "Replacement context observed",
            IbusCheckState::Unknown,
            "no live IBus engine activity is available to establish whether a normal field supplies surrounding text",
            Some("focus a normal text field, run `wayexpand ibus watch --seconds 30`, type harmless text, then rerun `wayexpand ibus status`".into()),
        );
    };
    let typed_normal = |field: &&crate::telemetry::IbusFieldActivity| {
        field.content_type == crate::telemetry::IbusContentTypeState::Normal
            // The app-scoped evdev route expands in these apps; their
            // missing surrounding text is not an IBus readiness failure.
            && !field.is_owned_by_evdev()
    };
    let mut normal_fields = reading
        .status
        .recent_fields
        .iter()
        .filter(|field| field.focused)
        .filter(typed_normal)
        .collect::<Vec<_>>();
    // The command is usually run from a terminal, which takes focus from the
    // field the user just typed in. When the focused field has seen no keys,
    // judge the recent normal fields that have, instead of reporting nothing.
    if !normal_fields.iter().any(|field| field.keys > 0) {
        normal_fields = reading
            .status
            .recent_fields
            .iter()
            .filter(typed_normal)
            .filter(|field| field.keys > 0)
            .collect();
    }
    // The opt-in preedit for fields without reliable surrounding text is
    // its own replacement contract too (WX-1230E-10): working as designed,
    // not broken, but experimental and unverified at the target, so it is
    // a warning rather than a pass, and never a failure. Judged first
    // (WX-1230F-10): while it is enabled it serves every eligible ordinary
    // field, and a field that also reported surrounding text, or a working
    // terminal, must not turn an active experimental mode into a pass.
    let experimental = normal_fields
        .iter()
        .filter(|field| field.keys > 0 && field.preedit_without_surrounding_active == Some(true))
        .count();
    if experimental > 0 {
        return check(
            "surrounding-text",
            "Replacement context observed",
            IbusCheckState::Warn,
            format!(
                "{experimental} of {} recent normal field(s) used the opt-in IBus preedit (`ibus_preedit_without_surrounding`), which serves every eligible ordinary field while it is enabled; replacement there does not rely on surrounding text, and actual insertion remains unverified",
                normal_fields.iter().filter(|field| field.keys > 0).count()
            ),
            None,
        );
    }
    if normal_fields
        .iter()
        .any(|field| field.keys > 0 && field.surrounding_reports > 0 && field.surrounding_nonempty)
    {
        return check(
            "surrounding-text",
            "Replacement context observed",
            IbusCheckState::Pass,
            "a recent normal IBus field supplied nonempty surrounding text; this does not certify replacement in another application",
            None,
        );
    }
    // IBus terminal-preedit is a separate replacement contract: a terminal
    // does not expose surrounding text, so the engine holds a literal trigger
    // as preedit and commits the replacement without deleting client text.
    // Treat that explicitly enabled path as configured for terminals only,
    // and only when its latest replacement was not refused: the same verdict
    // `wayexpand why` and the GUI give (`TerminalFieldState`), so status
    // never passes a terminal they report as refused. Target insertion
    // remains a separate, unverified check below.
    if normal_fields.iter().any(|field| {
        field.keys > 0
            && crate::telemetry::TerminalFieldState::of(field)
                == Some(crate::telemetry::TerminalFieldState::PreeditReady)
    }) {
        return check(
            "surrounding-text",
            "Replacement context observed",
            IbusCheckState::Pass,
            "a recent terminal field used enabled IBus preedit; terminal replacement does not rely on surrounding text, and actual insertion remains unverified",
            None,
        );
    }
    if normal_fields.iter().any(|field| field.keys > 0) {
        let detail = if normal_fields
            .iter()
            .any(|field| field.keys > 0 && !field.surrounding_capability)
        {
            "IBus received keys in a normal field, but the client did not advertise surrounding-text support; automatic replacement is refused for this field"
        } else if normal_fields.iter().any(|field| {
            field.keys > 0 && field.surrounding_reports > 0 && !field.surrounding_nonempty
        }) {
            "IBus received keys in a normal field, but the client reported only empty surrounding text; automatic replacement is refused for this field"
        } else {
            "IBus received keys in a normal field, but the client has not supplied usable surrounding text; automatic replacement remains unverified"
        };
        return check(
            "surrounding-text",
            "Replacement context observed",
            IbusCheckState::Fail,
            detail,
            Some("use a text field that exposes surrounding text for automatic replacement; otherwise open Quick Picker and copy a plain-text snippet for manual paste".into()),
        );
    }
    check(
        "surrounding-text",
        "Replacement context observed",
        IbusCheckState::Unknown,
        "no recent normal field has supplied nonempty surrounding text; input delivery and replacement context are separate checks",
        Some("focus a normal text field, run `wayexpand ibus watch --seconds 30`, type harmless text, then rerun `wayexpand ibus status`".into()),
    )
}

fn target_insertion_check(activity: Option<&IbusStatusReading>) -> IbusCheck {
    let Some(reading) = activity.filter(|reading| reading.live) else {
        return check(
            "target-insertion",
            "Target application result",
            IbusCheckState::Unknown,
            "no live IBus engine outcome is available",
            Some(
                "run `wayexpand debug --test` in a disposable text field; it uses a known harmless tutorial snippet only. If none is configured, create one in the GUI or preview a specific snippet and pass its trigger explicitly".into(),
            ),
        );
    };
    if reading
        .status
        .recent_fields
        .iter()
        .any(|field| field.output_failures > 0)
    {
        return check(
            "target-insertion",
            "Target application result",
            IbusCheckState::Fail,
            "the IBus engine recorded an output failure; target text may be partial",
            Some("inspect the target field and do not retry blindly; after recovery, run `wayexpand debug --test` in a disposable field if the tutorial snippet is configured, or explicitly select a snippet after reviewing its preview".into()),
        );
    }
    if reading.status.totals.expansions > 0 {
        check(
            "target-insertion",
            "Target application result",
            IbusCheckState::Warn,
            "IBus emitted replacement actions, but the client does not acknowledge the resulting target text",
            Some("visually confirm the text or run `wayexpand debug --test` in this application; it selects only a known harmless tutorial snippet, when configured".into()),
        )
    } else {
        check(
            "target-insertion",
            "Target application result",
            IbusCheckState::Unknown,
            "no replacement has been emitted in the current engine session",
            Some(
                "run `wayexpand debug --test` in a disposable text field; it uses a known harmless tutorial snippet only. If none is configured, create one in the GUI or preview a specific snippet and pass its trigger explicitly".into(),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WX-1229-01: the engine's own connection decides which daemon serves
    /// keys; a stale or competing bus address is reported, never passed.
    #[test]
    fn daemon_identity_tells_competing_and_stale_daemons_from_a_healthy_one() {
        // The GNOME 48 race: the address names the --xim replacement, the
        // engine and the Shell's input method stay on the startup daemon.
        let competing =
            daemon_identity_check(Some((Some(13118), Some(13118))), &[13140], &[13118, 13140]);
        assert_eq!(competing.state, IbusCheckState::Warn);
        assert!(
            competing.detail.contains("names pid 13140"),
            "{}",
            competing.detail
        );
        assert!(competing.detail.contains("connected to pid 13118"));
        assert!(competing
            .fix
            .as_deref()
            .unwrap()
            .contains("never stops IBus"));

        let healthy = daemon_identity_check(Some((Some(2733), Some(2733))), &[2733], &[2733]);
        assert_eq!(healthy.state, IbusCheckState::Pass, "{}", healthy.detail);

        let stale = daemon_identity_check(Some((Some(2733), Some(2733))), &[759943], &[2733]);
        assert_eq!(stale.state, IbusCheckState::Warn);
        assert!(stale.detail.contains("stale address"), "{}", stale.detail);

        let foreign_launcher =
            daemon_identity_check(Some((Some(13140), Some(13118))), &[13140], &[13118, 13140]);
        assert_eq!(foreign_launcher.state, IbusCheckState::Warn);
        assert!(foreign_launcher.detail.contains("pid 13118 launched it"));

        // A stale address is reported even when another display's is live.
        let one_stale =
            daemon_identity_check(Some((Some(2733), Some(2733))), &[2733, 759943], &[2733]);
        assert_eq!(one_stale.state, IbusCheckState::Warn);
        assert!(
            one_stale.detail.contains("pid 759943"),
            "{}",
            one_stale.detail
        );

        // An engine started by hand has a shell as its parent: that is not
        // a foreign daemon, and a healthy address passes.
        let by_hand = daemon_identity_check(Some((Some(2733), Some(5555))), &[2733], &[2733]);
        assert_eq!(by_hand.state, IbusCheckState::Pass, "{}", by_hand.detail);
        // ...and a competing address is still found.
        let by_hand_competing =
            daemon_identity_check(Some((Some(2733), Some(5555))), &[4000], &[2733, 4000]);
        assert!(by_hand_competing.detail.contains("names pid 4000"));

        let older_engine = daemon_identity_check(Some((None, None)), &[2733], &[2733]);
        assert_eq!(older_engine.state, IbusCheckState::Unknown);

        let not_running = daemon_identity_check(None, &[2733], &[2733]);
        assert_eq!(not_running.state, IbusCheckState::Skip);

        // A second daemon the address does not name is mentioned, not a fault.
        let extra = daemon_identity_check(Some((Some(2733), Some(2733))), &[2733], &[2733, 4000]);
        assert_eq!(extra.state, IbusCheckState::Pass);
        assert!(extra.detail.contains("1 other ibus-daemon"));
    }

    #[test]
    fn bus_address_files_of_other_machines_are_ignored() {
        let suffixes = vec!["-unix-wayland-0".to_owned(), "-unix-0".to_owned()];
        let id = Some("abc123");
        assert!(address_file_is_this_sessions(
            "abc123-unix-wayland-0",
            id,
            &suffixes
        ));
        assert!(address_file_is_this_sessions(
            "abc123-unix-0",
            id,
            &suffixes
        ));
        assert!(!address_file_is_this_sessions(
            "fff999-unix-wayland-0",
            id,
            &suffixes
        ));
        assert!(!address_file_is_this_sessions(
            "abc123-unix-wayland-1",
            id,
            &suffixes
        ));
        assert!(!address_file_is_this_sessions(
            "abc123-unix-10",
            id,
            &suffixes
        ));
        // Without a machine ID only the display decides.
        assert!(address_file_is_this_sessions(
            "fff999-unix-0",
            None,
            &suffixes
        ));
    }

    #[test]
    fn missing_ibus_package_command_matches_supported_distribution_families() {
        for (release, expected) in [
            ("ID=ubuntu\nID_LIKE=debian\n", Some("sudo apt install ibus")),
            (
                "ID=fedora\nID_LIKE=\"rhel centos\"\n",
                Some("sudo dnf install ibus"),
            ),
            ("ID=arch\n", Some("sudo pacman -S ibus")),
            ("ID=opensuse-tumbleweed\n", Some("sudo zypper install ibus")),
            ("ID=nixos\n", None),
            ("ID=unknown\nID_LIKE=other\n", None),
        ] {
            assert_eq!(ibus_package_install_command(release), expected, "{release}");
        }
    }

    #[test]
    fn missing_ibus_package_is_offered_as_structured_data() {
        assert_eq!(
            ibus_package_install("ID=fedora\n"),
            Some(IbusPackageInstall {
                manager: "dnf",
                package: "ibus",
                command: "sudo dnf install ibus",
            })
        );
        assert_eq!(
            ibus_package_install("ID=arch\n").map(|install| install.manager),
            Some("pacman")
        );
        assert_eq!(ibus_package_install("ID=nixos\n"), None);
        assert_eq!(
            missing_ibus_package_fix_for(ibus_package_install("ID=ubuntu\n")),
            "Install IBus with: `sudo apt install ibus`."
        );
        // The install comes from the typed remediation set with the check,
        // whatever the fix text says.
        let ubuntu = ibus_package_install("ID=ubuntu\n");
        let mut missing = missing_ibus_tools_check(ubuntu);
        assert_eq!(missing.state, IbusCheckState::Fail);
        assert_eq!(ibus_package_install_for(&missing), ubuntu);
        missing.fix = Some("Installieren Sie IBus.".into());
        assert_eq!(ibus_package_install_for(&missing), ubuntu);
        // An unrecognized distribution has text advice but no action.
        let unknown = missing_ibus_tools_check(None);
        assert!(unknown.fix.is_some());
        assert_eq!(ibus_package_install_for(&unknown), None);
        // A check with the same fix text but no remediation offers none.
        let other = check(
            "component",
            "component",
            IbusCheckState::Fail,
            "missing",
            Some(missing_ibus_package_fix()),
        );
        assert_eq!(ibus_package_install_for(&other), None);
    }

    #[test]
    fn root_directories_writable_by_a_system_group_are_trusted() {
        assert!(root_directory_mode_is_trusted(0o755, 0));
        assert!(
            root_directory_mode_is_trusted(0o2775, 50),
            "Debian /usr/local"
        );
        assert!(!root_directory_mode_is_trusted(0o775, 1000));
        assert!(!root_directory_mode_is_trusted(0o757, 0));
        assert!(!root_directory_mode_is_trusted(0o777, 50));
    }

    #[test]
    fn kwin_input_method_parser_accepts_kconfig_environment_marker() {
        let value = "/usr/share/applications/org.freedesktop.IBus.Panel.Wayland.Gtk3.desktop";
        assert_eq!(
            parse_kwin_input_method(&format!("[Wayland]\nInputMethod[$e]={value}\n")),
            Some(value.to_owned())
        );
        assert_eq!(
            parse_kwin_input_method(&format!("[Wayland]\nInputMethod={value}\n")),
            Some(value.to_owned())
        );
        assert_eq!(
            parse_kwin_input_method(&format!(
                "[Other]\nInputMethod[$e]={value}\n[Wayland]\nVirtualKeyboardEnabled=true\n"
            )),
            None
        );
    }

    #[test]
    fn denied_ibus_replacement_has_the_stable_policy_finding() {
        let denied = check(
            "consent",
            "Replacements are allowed",
            IbusCheckState::Fail,
            "replacement is disabled by policy",
            Some("review and authorize replacement".into()),
        );
        assert_eq!(denied.problem_id, Some("WX-POLICY-001"));
    }

    #[test]
    fn generic_ibus_registration_and_selection_failures_have_stable_ids() {
        let registration = check(
            "registered",
            "Engine registered",
            IbusCheckState::Fail,
            "missing",
            None,
        );
        let selection = check(
            "selected",
            "Engine selected",
            IbusCheckState::Fail,
            "not selected",
            None,
        );
        assert_eq!(registration.problem_id, Some("WX-IBUS-001"));
        assert_eq!(selection.problem_id, Some("WX-IBUS-002"));
    }

    #[test]
    fn generic_ibus_runtime_checks_have_stable_ids_for_each_outcome() {
        let no_input = check(
            "field-input",
            "Normal-field input observed",
            IbusCheckState::Unknown,
            "no safe-field activity observed",
            None,
        );
        assert_eq!(no_input.problem_id, Some("WX-IBUS-003"));

        for (state, expected) in [
            (IbusCheckState::Fail, "WX-IBUS-005"),
            (IbusCheckState::Warn, "WX-IBUS-006"),
            (IbusCheckState::Unknown, "WX-IBUS-007"),
        ] {
            let insertion = check(
                "target-insertion",
                "Target application result",
                state,
                "target text was not independently verified",
                None,
            );
            assert_eq!(insertion.problem_id, Some(expected));
        }

        for state in [IbusCheckState::Pass, IbusCheckState::Skip] {
            assert_eq!(
                check("target-insertion", "", state, "", None).problem_id,
                None
            );
        }
    }

    #[test]
    fn manifest_parsing_reads_the_component_name_not_the_engine_name() {
        let directory =
            std::env::temp_dir().join(format!("wayexpand-chain-manifest-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("wayexpand-ibus.xml"),
            include_str!("../../../desktop/wayexpand-ibus.xml"),
        )
        .unwrap();
        let manifest = IbusManifest::find_in(std::slice::from_ref(&directory)).unwrap();
        assert_eq!(manifest.name.as_deref(), Some(BUS_NAME));
        assert_eq!(manifest.exec.as_deref(), Some("wayexpand-ibus"));
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn exec_resolution_honors_absolute_paths_and_the_daemon_path() {
        assert_eq!(
            resolve_exec("/bin/sh -c x", None),
            Some(PathBuf::from("/bin/sh"))
        );
        assert_eq!(resolve_exec("/nonexistent/wayexpand-ibus", None), None);
        assert_eq!(
            resolve_exec("sh", Some(OsStr::new("/nonexistent:/bin"))),
            Some(PathBuf::from("/bin/sh"))
        );
        assert_eq!(resolve_exec("sh", Some(OsStr::new("/nonexistent"))), None);
    }

    #[test]
    fn shared_ibus_manifest_cannot_bind_the_engine_to_one_users_home() {
        let homes = vec![PathBuf::from("/home/alice"), PathBuf::from("/home/bob")];
        let shared_manifest = Path::new("/usr/share/ibus/component/wayexpand.xml");
        let alice_engine = Path::new("/home/alice/.local/bin/wayexpand-ibus");
        let bob_engine = Path::new("/home/bob/.local/bin/wayexpand-ibus");
        let shared_engine = Path::new("/usr/local/libexec/wayexpand/wayexpand-ibus");
        let per_user_manifest = Path::new("/home/alice/.local/share/ibus/component/wayexpand.xml");

        // A different account must diagnose Alice's path too.
        assert!(shared_manifest_uses_user_home(
            shared_manifest,
            alice_engine,
            &homes
        ));
        assert!(!shared_manifest_uses_user_home(
            shared_manifest,
            shared_engine,
            &homes
        ));
        assert!(!shared_manifest_uses_user_home(
            per_user_manifest,
            alice_engine,
            &homes
        ));
        assert!(shared_manifest_uses_user_home(
            shared_manifest,
            bob_engine,
            &homes
        ));
    }

    #[test]
    fn shared_ibus_executable_must_have_trusted_owner_and_mode() {
        assert!(trusted_shared_file_metadata(true, 0, 0o755, true));
        assert!(trusted_shared_file_metadata(true, 0, 0o750, true));
        assert!(!trusted_shared_file_metadata(true, 1000, 0o755, true));
        assert!(!trusted_shared_file_metadata(false, 0, 0o755, true));
        assert!(!trusted_shared_file_metadata(true, 0, 0o644, true));
        assert!(!trusted_shared_file_metadata(true, 0, 0o775, true));
        assert!(!trusted_shared_file_metadata(true, 0, 0o777, true));
        assert!(trusted_shared_file_metadata(true, 0, 0o644, false));
        assert!(!trusted_shared_file_metadata(true, 0, 0o666, false));
        assert!(!trusted_shared_file_metadata(true, 1000, 0o644, false));
    }

    #[test]
    fn shared_file_check_rejects_a_safe_target_reached_through_a_user_path() {
        use std::os::unix::fs::symlink;

        let path = std::env::temp_dir().join(format!(
            "wayexpand-ibus-trust-link-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let _ = fs::remove_file(&path);
        symlink("/usr/bin/env", &path).expect("create test symlink");
        assert!(
            !shared_file_is_trusted(&path, true),
            "a root-owned target must not make its user-controlled path trustworthy"
        );
        fs::remove_file(path).expect("remove test symlink");
    }

    #[test]
    fn shared_ibus_manifest_scope_failure_has_stable_problem_id() {
        let failure = check(
            "manifest-scope",
            "Shared IBus registration is multi-user safe",
            IbusCheckState::Fail,
            "shared manifest points to one user's executable",
            Some("repair the system integration".into()),
        );
        assert_eq!(failure.problem_id, Some("WX-IBUS-MULTIUSER-001"));
    }

    #[test]
    fn environment_parsing_splits_on_the_first_equals_sign() {
        let path = std::env::temp_dir().join(format!("wayexpand-chain-env-{}", std::process::id()));
        fs::write(&path, b"IBUS_COMPONENT_PATH=/a:/b\0WEIRD=x=y\0NOEQUALS\0").unwrap();
        let environment = read_environment(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let process = IbusDaemonProcess {
            pid: 1,
            environment: Some(environment),
        };
        assert_eq!(process.var("WEIRD"), Some(OsStr::new("x=y")));
        assert_eq!(
            process.component_directories(),
            (vec![PathBuf::from("/a"), PathBuf::from("/b")], true)
        );
    }

    #[test]
    fn readiness_reports_each_condition_separately() {
        let report = IbusChainReport {
            desktop: IbusDesktop::Unknown,
            checks: vec![
                check("component", "", IbusCheckState::Pass, "", None),
                check("manifest", "", IbusCheckState::Pass, "", None),
                check("registered", "", IbusCheckState::Pass, "", None),
                check("daemon", "", IbusCheckState::Pass, "", None),
                check("selected", "", IbusCheckState::Warn, "", None),
            ],
            activity: None,
        };
        let readiness = report.readiness();
        // Installed and registered says nothing about selection, a running
        // engine, received text, or expansion.
        assert!(readiness.component_installed && readiness.registered && readiness.ibus_running);
        assert!(!readiness.selected);
        assert!(
            !readiness.engine_running
                && !readiness.text_received
                && !readiness.output_emitted_unverified
        );
        assert!(!readiness.replacement_context_received);
        assert_eq!(readiness.stages().len(), 8);
    }

    #[test]
    fn configured_gnome_route_needs_field_input_and_target_confirmation() {
        let pass = |id| check(id, "", IbusCheckState::Pass, "", None);
        let report = IbusChainReport {
            desktop: IbusDesktop::Gnome,
            checks: vec![
                pass("component"),
                pass("manifest"),
                pass("registered"),
                pass("consent"),
                pass("gnome-session"),
                pass("gnome-source-registered"),
                pass("daemon"),
                pass("selected"),
                pass("engine"),
                pass("gnome-source-active"),
                pass("field-input"),
                check(
                    "surrounding-text",
                    "",
                    IbusCheckState::Unknown,
                    "replacement context has not been observed",
                    None,
                ),
                check(
                    "target-insertion",
                    "",
                    IbusCheckState::Unknown,
                    "target effect is not observable",
                    None,
                ),
            ],
            activity: None,
        };
        assert_eq!(report.configuration_readiness(), IbusCheckState::Pass);
        assert_eq!(report.operational_readiness(), IbusCheckState::Unknown);
        assert!(!report.ready());
    }

    #[test]
    fn unknown_is_not_aggregated_as_pass() {
        let report = IbusChainReport {
            desktop: IbusDesktop::KdeWayland,
            checks: vec![check(
                "field-input",
                "",
                IbusCheckState::Unknown,
                "not observed",
                None,
            )],
            activity: None,
        };
        assert_eq!(report.operational_readiness(), IbusCheckState::Unknown);
        assert!(!report.ready());
    }

    #[test]
    fn missing_surrounding_text_is_not_a_failure_without_field_evidence() {
        let unknown = check(
            "surrounding-text",
            "Replacement context observed",
            IbusCheckState::Unknown,
            "no field input has been observed",
            None,
        );
        let unsupported = check(
            "surrounding-text",
            "Replacement context observed",
            IbusCheckState::Fail,
            "input arrived without replacement context",
            None,
        );
        assert_eq!(unknown.problem_id, None);
        assert_eq!(unsupported.problem_id, Some("WX-IBUS-008"));
    }

    #[test]
    fn gnome_wayland_session_requires_shell_bus_evidence() {
        let detected = gnome_session_check_from("GNOME", "wayland", true, Some(true), false);
        assert_eq!(detected.state, IbusCheckState::Pass);
        let missing_shell = gnome_session_check_from("GNOME", "wayland", true, Some(false), false);
        assert_eq!(missing_shell.state, IbusCheckState::Fail);
        let unavailable_shell_probe =
            gnome_session_check_from("GNOME", "wayland", true, None, false);
        assert_eq!(unavailable_shell_probe.state, IbusCheckState::Unknown);
        let x11 = gnome_session_check_from("GNOME", "x11", false, Some(true), true);
        assert_eq!(x11.state, IbusCheckState::Warn);
    }

    #[test]
    fn daemon_process_presence_without_bus_evidence_is_not_a_pass() {
        let process = IbusDaemonProcess {
            pid: 123,
            environment: None,
        };
        let unavailable = ibus_daemon_check_from(Some(&process), None, IbusDesktop::Gnome);
        assert_eq!(unavailable.state, IbusCheckState::Unknown);
        assert!(unavailable.title.contains("private bus"));
        let unresponsive = ibus_daemon_check_from(Some(&process), Some(false), IbusDesktop::Gnome);
        assert_eq!(unresponsive.state, IbusCheckState::Fail);
        assert_eq!(unresponsive.problem_id, Some("WX-IBUS-004"));
        assert!(unresponsive.detail.contains("private IBus D-Bus"));
        let responsive = ibus_daemon_check_from(Some(&process), Some(true), IbusDesktop::Gnome);
        assert_eq!(responsive.state, IbusCheckState::Pass);
        assert!(responsive.detail.contains("address reported by `ibus`"));
    }

    #[test]
    fn gnome_registration_and_activation_are_separate_findings() {
        let (registered, active) = gnome_source_checks(
            Some("[('xkb', 'us'), ('ibus', 'wayexpand')]"),
            Some(("ibus", "wayexpand")),
        );
        assert_eq!(registered.state, IbusCheckState::Pass);
        assert_eq!(active.state, IbusCheckState::Pass);

        let (registered, active) =
            gnome_source_checks(Some("[('xkb', 'us')]"), Some(("xkb", "us")));
        assert_eq!(registered.state, IbusCheckState::Fail);
        assert_eq!(
            registered.fix.as_deref(),
            Some("wayexpand repair --gnome-input-source")
        );
        assert_eq!(registered.problem_id, Some("WX-GNOME-IM-001"));
        assert_eq!(active.state, IbusCheckState::Unknown);

        let (registered, active) = gnome_source_checks(
            Some("[('xkb', 'us'), ('ibus', 'wayexpand')]"),
            Some(("xkb", "us")),
        );
        assert_eq!(registered.state, IbusCheckState::Pass);
        assert_eq!(active.state, IbusCheckState::Warn);
    }

    #[test]
    fn deprecated_current_value_cannot_confirm_gnome_activation() {
        // `current` may read back the requested index while GNOME continues
        // using another source. The diagnostic intentionally accepts no
        // setting value as activation evidence.
        let (_, active) = gnome_source_checks(Some("[('xkb', 'us'), ('ibus', 'wayexpand')]"), None);
        assert_eq!(active.state, IbusCheckState::Unknown);
        assert!(active
            .detail
            .contains("live input-source bridge is unavailable"));

        let (_, active) = gnome_source_checks(
            Some("[('xkb', 'us'), ('ibus', 'wayexpand')]"),
            Some(("xkb", "de")),
        );
        assert_eq!(active.state, IbusCheckState::Warn);
    }

    /// WX-1229-02: the profile check reports what the matcher actually
    /// serves, without profile names or application IDs.
    #[test]
    fn application_profile_check_reports_served_profiles_and_pauses() {
        use crate::telemetry::IbusProfileStatus;
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let reading = |profiles: Option<IbusProfileStatus>| {
            let mut status = telemetry.snapshot();
            status.application_profiles = profiles;
            IbusStatusReading { status, live: true }
        };
        let profiles = |assigned, loaded, failed| IbusProfileStatus {
            assigned_applications: assigned,
            profiles_loaded: loaded,
            profiles_failed: failed,
            ..IbusProfileStatus::default()
        };
        let state = |reading: &IbusStatusReading| application_profiles_check(Some(reading)).state;

        assert_eq!(state(&reading(None)), IbusCheckState::Unknown);
        assert_eq!(
            state(&reading(Some(profiles(0, 0, 0)))),
            IbusCheckState::Pass
        );
        assert_eq!(
            state(&reading(Some(profiles(2, 1, 0)))),
            IbusCheckState::Pass
        );
        let broken = application_profiles_check(Some(&reading(Some(profiles(2, 1, 1)))));
        assert_eq!(broken.state, IbusCheckState::Fail);
        // Doctor counts only checks with a problem ID.
        assert_eq!(broken.problem_id, Some("WX-IBUS-PROFILES-001"));
        assert!(broken.detail.contains("1 assigned profile"));
        let mut rejected = profiles(0, 0, 0);
        rejected.assignments_error = Some("profile assignments are invalid".into());
        rejected.assignments_unavailable = true;
        assert_eq!(
            state(&reading(Some(rejected.clone()))),
            IbusCheckState::Fail
        );
        rejected.assignments_unavailable = false;
        assert_eq!(
            state(&reading(Some(rejected.clone()))),
            IbusCheckState::Warn
        );
        // A kept assignment naming a profile that no longer loads still
        // fails, behind the rejected file.
        rejected.assigned_applications = 1;
        rejected.profiles_failed = 1;
        let kept_broken = application_profiles_check(Some(&reading(Some(rejected))));
        assert_eq!(kept_broken.state, IbusCheckState::Fail);
        assert!(kept_broken
            .detail
            .contains("1 assigned profile(s) could not be loaded"));

        // The latest field paused because its application was unknown.
        let field = telemetry.focus_in(None);
        telemetry.field_profile(Some(field), None, Some("paused-unknown-application"));
        let unknown = application_profiles_check(Some(&reading(Some(profiles(1, 1, 0)))));
        assert_eq!(unknown.state, IbusCheckState::Warn);
        assert!(unknown.detail.contains("could not be identified"));
        assert_eq!(unknown.problem_id, None);

        assert_eq!(application_profiles_check(None).state, IbusCheckState::Skip);
    }

    #[test]
    fn configuration_generation_requires_the_expected_source_path() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let expected_path = wayexpand_core::default_config_path();
        telemetry.set_config_active_path(&expected_path);
        telemetry.config_generation_published(7, 0);
        let mut status = telemetry.snapshot();
        let reading = IbusStatusReading {
            status: status.clone(),
            live: true,
        };
        assert_eq!(
            config_generation_check(Some(&reading)).state,
            IbusCheckState::Pass
        );

        status.config_active_path = Some("/tmp/another-expansions.toml".into());
        let reading = IbusStatusReading { status, live: true };
        let check = config_generation_check(Some(&reading));
        assert_eq!(check.state, IbusCheckState::Fail);
        assert!(check.detail.contains("expected"));
    }

    #[test]
    fn missing_active_config_path_is_unknown_not_a_confirmed_mismatch() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        telemetry.config_generation_published(1, 0);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };

        let check = config_generation_check(Some(&reading));
        assert_eq!(check.state, IbusCheckState::Unknown);
        assert_eq!(check.problem_id, Some("WX-IBUS-RELOAD-001"));
        assert!(check
            .detail
            .contains("has not reported which configuration path"));
        assert!(check
            .fix
            .as_deref()
            .is_some_and(|step| step.contains("restart the WayExpand IBus engine")));
    }

    #[test]
    fn field_input_pass_is_aggregate_and_never_claims_app_identity() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let field = telemetry.focus_in(None);
        telemetry.capabilities(Some(field), true);
        telemetry.content_type(Some(field), false);
        telemetry.surrounding_text(Some(field), true);
        telemetry.key(Some(field), true);
        // The client can close or blur before diagnostics are collected. The
        // recorded input remains valid historical evidence for this context.
        telemetry.focus_out(Some(field));
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        assert_eq!(
            field_input_check(Some(&reading)).state,
            IbusCheckState::Pass
        );
        let observed = field_input_check(Some(&reading));
        assert!(observed
            .detail
            .contains("application identity are not recorded"));
        assert!(observed.detail.contains("particular browser"));
        assert!(observed.detail.contains("may no longer be focused"));

        let missing = field_input_check(None);
        assert_eq!(missing.state, IbusCheckState::Unknown);
        assert!(missing.detail.contains("no live IBus engine activity"));
        let fix = missing
            .fix
            .expect("missing field activity has safe guidance");
        assert!(fix.contains("wayexpand ibus watch --seconds 30"));
        assert!(fix.contains("only counters are recorded"));
    }

    #[test]
    fn actual_surrounding_reports_prove_field_input_even_if_capability_flag_is_absent() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let field = telemetry.focus_in(None);
        telemetry.content_type(Some(field), false);
        telemetry.surrounding_text(Some(field), true);
        telemetry.key(Some(field), true);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        assert_eq!(
            field_input_check(Some(&reading)).state,
            IbusCheckState::Pass
        );
    }

    #[test]
    fn surrounding_text_check_distinguishes_delivered_input_from_replacement_support() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let field = telemetry.focus_in(None);
        telemetry.content_type(Some(field), false);
        telemetry.capabilities(Some(field), false);
        telemetry.key(Some(field), true);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };

        let unsupported = surrounding_text_check(Some(&reading));
        assert_eq!(unsupported.state, IbusCheckState::Fail);
        assert_eq!(unsupported.problem_id, Some("WX-IBUS-008"));
        assert!(unsupported.detail.contains("received keys"));
        assert!(unsupported.fix.unwrap().contains("Quick Picker"));

        let no_field_activity = IbusStatusReading {
            status: crate::telemetry::IbusTelemetry::new().snapshot(),
            live: true,
        };
        let unknown = surrounding_text_check(Some(&no_field_activity));
        assert_eq!(unknown.state, IbusCheckState::Unknown);
        assert_eq!(unknown.problem_id, None);
    }

    /// WX-1230E-10: a normal field served by the opt-in preedit mode is
    /// not reported as failing for its missing surrounding text.
    #[test]
    fn opt_in_preedit_without_surrounding_is_a_warning_not_a_failure() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let field = telemetry.focus_in(None);
        telemetry.content_type(Some(field), false);
        telemetry.capabilities(Some(field), false);
        telemetry.preedit_without_surrounding(Some(field), true);
        telemetry.key(Some(field), true);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        let check = surrounding_text_check(Some(&reading));
        assert_eq!(check.state, IbusCheckState::Warn, "{}", check.detail);
        assert!(check.detail.contains("ibus_preedit_without_surrounding"));
        telemetry.preedit_without_surrounding(Some(field), false);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        assert_eq!(
            surrounding_text_check(Some(&reading)).state,
            IbusCheckState::Fail
        );
        telemetry.preedit_without_surrounding(Some(field), true);
        // WX-1230F-10: nonempty surrounding text reported by the same
        // field does not turn the experimental mode into a pass.
        telemetry.surrounding_text(Some(field), true);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        assert_eq!(
            surrounding_text_check(Some(&reading)).state,
            IbusCheckState::Warn
        );
        // With the mode off, the same field's surrounding text passes.
        telemetry.preedit_without_surrounding(Some(field), false);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        assert_eq!(
            surrounding_text_check(Some(&reading)).state,
            IbusCheckState::Pass
        );
    }

    #[test]
    fn enabled_terminal_preedit_is_a_terminal_only_replacement_context() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let field = telemetry.focus_in(None);
        telemetry.content_type(Some(field), false);
        telemetry.capabilities(Some(field), false);
        telemetry.terminal_purpose(Some(field), true, true);
        telemetry.key(Some(field), true);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };

        let terminal = surrounding_text_check(Some(&reading));
        assert_eq!(terminal.state, IbusCheckState::Pass);
        assert!(terminal.detail.contains("terminal field"));
        assert!(terminal.detail.contains("unverified"));

        let browser = crate::telemetry::IbusTelemetry::new();
        let field = browser.focus_in(None);
        browser.content_type(Some(field), false);
        browser.capabilities(Some(field), false);
        browser.terminal_purpose(Some(field), false, true);
        browser.key(Some(field), true);
        let reading = IbusStatusReading {
            status: browser.snapshot(),
            live: true,
        };
        assert_eq!(
            surrounding_text_check(Some(&reading)).state,
            IbusCheckState::Fail
        );

        // A terminal whose latest preedit replacement was refused is not a
        // ready replacement context, as `wayexpand why` reports it.
        let refused = crate::telemetry::IbusTelemetry::new();
        let field = refused.focus_in(None);
        refused.content_type(Some(field), false);
        refused.capabilities(Some(field), false);
        refused.terminal_purpose(Some(field), true, true);
        refused.key(Some(field), true);
        refused.refusal(
            Some(field),
            crate::telemetry::IbusRefusal::SurroundingTextMismatch,
        );
        let reading = IbusStatusReading {
            status: refused.snapshot(),
            live: true,
        };
        assert_eq!(
            crate::telemetry::TerminalFieldState::of(&reading.status.recent_fields[0]),
            Some(crate::telemetry::TerminalFieldState::ReplacementRefused)
        );
        assert_ne!(
            surrounding_text_check(Some(&reading)).state,
            IbusCheckState::Pass
        );
    }

    #[test]
    fn fields_owned_by_the_evdev_route_do_not_fail_ibus_replacement_readiness() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let terminal = telemetry.focus_in(None);
        telemetry.content_type(Some(terminal), false);
        telemetry.capabilities(Some(terminal), false);
        for _ in 0..3 {
            telemetry.key_owned_by_evdev(Some(terminal));
        }
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        let field = reading.status.recent_fields.last().unwrap();
        assert_eq!(field.keys, 3);
        assert_eq!(field.keys_owned_by_evdev, 3);
        assert_eq!(
            crate::IbusFieldVerdict::of(field),
            crate::IbusFieldVerdict::EvdevRoute
        );
        assert_eq!(
            surrounding_text_check(Some(&reading)).state,
            IbusCheckState::Unknown
        );

        // A key IBus itself captured in the same field is still judged.
        telemetry.key(Some(terminal), true);
        let mixed = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        assert_eq!(
            surrounding_text_check(Some(&mixed)).state,
            IbusCheckState::Fail
        );
    }

    #[test]
    fn replacement_context_survives_focus_moving_to_the_terminal_running_status() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let editor = telemetry.focus_in(None);
        telemetry.content_type(Some(editor), false);
        telemetry.capabilities(Some(editor), true);
        telemetry.surrounding_text(Some(editor), true);
        telemetry.key(Some(editor), true);
        // `wayexpand ibus status` is typed in a terminal that IBus sees as a
        // new, idle field.
        let terminal = telemetry.focus_in(Some(editor));
        telemetry.content_type(Some(terminal), false);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        assert_eq!(
            surrounding_text_check(Some(&reading)).state,
            IbusCheckState::Pass
        );
    }

    #[test]
    fn surrounding_text_from_a_different_field_cannot_prove_replacement_support() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let context_only_field = telemetry.focus_in(None);
        telemetry.content_type(Some(context_only_field), false);
        telemetry.surrounding_text(Some(context_only_field), true);

        let input_field = telemetry.focus_in(Some(context_only_field));
        telemetry.content_type(Some(input_field), false);
        telemetry.capabilities(Some(input_field), true);
        telemetry.key(Some(input_field), true);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };

        assert_eq!(
            field_input_check(Some(&reading)).state,
            IbusCheckState::Pass
        );
        let replacement = surrounding_text_check(Some(&reading));
        assert_eq!(replacement.state, IbusCheckState::Fail);
        assert_eq!(replacement.problem_id, Some("WX-IBUS-008"));
        assert!(replacement.detail.contains("received keys"));
    }

    #[test]
    fn kde_wayland_rejects_legacy_toolkit_overrides() {
        let clean = plasma_toolkit_environment_check(Some("XMODIFIERS=@im=ibus\n"));
        assert_eq!(clean.state, IbusCheckState::Pass);
        assert!(clean.detail.contains("native Wayland clients"));

        let legacy = plasma_toolkit_environment_check(Some(
            "GTK_IM_MODULE=ibus\nQT_IM_MODULE=ibus\nXMODIFIERS=@im=ibus\n",
        ));
        assert_eq!(legacy.state, IbusCheckState::Warn);
        assert_eq!(legacy.problem_id, Some("WX-IBUS-TOOLKIT-001"));
        assert!(legacy.detail.contains("GTK_IM_MODULE"));
        assert!(legacy.detail.contains("QT_IM_MODULE"));
        assert!(!legacy.detail.contains("XMODIFIERS"));

        let unavailable = plasma_toolkit_environment_check(None);
        assert_eq!(unavailable.state, IbusCheckState::Unknown);
        assert_eq!(unavailable.problem_id, Some("WX-IBUS-TOOLKIT-001"));

        let report = IbusChainReport {
            desktop: IbusDesktop::KdeWayland,
            checks: vec![
                check("daemon", "", IbusCheckState::Pass, "", None),
                check("selected", "", IbusCheckState::Pass, "", None),
                check("engine", "", IbusCheckState::Pass, "", None),
                check("desktop", "", IbusCheckState::Pass, "", None),
                check("field-input", "", IbusCheckState::Pass, "", None),
                check("target-insertion", "", IbusCheckState::Pass, "", None),
                check(
                    "desktop-shell-environment",
                    "",
                    IbusCheckState::Pass,
                    "",
                    None,
                ),
                clean,
            ],
            activity: None,
        };
        assert_eq!(report.operational_readiness(), IbusCheckState::Pass);
        assert!(report.ready());

        let mut legacy_toolkit = report;
        legacy_toolkit.checks.pop();
        legacy_toolkit.checks.push(legacy);
        assert_eq!(legacy_toolkit.operational_readiness(), IbusCheckState::Warn);
        assert!(!legacy_toolkit.ready());
    }

    #[test]
    fn plasma_shell_environment_check_rejects_legacy_wayland_overrides() {
        let clean = vec![vec![(
            OsString::from("XMODIFIERS"),
            OsString::from("@im=ibus"),
        )]];
        assert_eq!(
            plasma_shell_environment_check(Some(clean)).state,
            IbusCheckState::Pass
        );
        let legacy = plasma_shell_environment_check(Some(vec![vec![(
            OsString::from("GTK_IM_MODULE"),
            OsString::from("ibus"),
        )]]));
        assert_eq!(legacy.state, IbusCheckState::Warn);
        assert_eq!(legacy.problem_id, Some("WX-IBUS-TOOLKIT-001"));
        assert!(legacy.fix.as_deref().unwrap().contains("log out of Plasma"));
        assert!(legacy.detail.contains("GTK_IM_MODULE"));

        let unavailable = plasma_shell_environment_check(None);
        assert_eq!(unavailable.state, IbusCheckState::Unknown);
    }

    #[test]
    fn missing_kwin_ibus_bridge_is_a_stable_failure() {
        let check = kwin_input_method_check(None, false, None);
        assert_eq!(check.state, IbusCheckState::Fail);
        assert_eq!(check.problem_id, Some("WX-KWIN-IBUS-001"));
        assert!(check.detail.contains("helper is not running"));
        assert!(check.fix.as_deref().unwrap().contains("log out of Plasma"));
    }

    #[test]
    fn missing_kwin_virtual_keyboard_has_a_stable_repair_finding() {
        for configured in [None, Some("")] {
            let check = kwin_unconfigured_input_method(configured);
            assert_eq!(check.state, IbusCheckState::Fail);
            assert_eq!(check.problem_id, Some("WX-KWIN-IBUS-001"));
            assert!(check.detail.contains("no Virtual Keyboard"));
            assert!(check.detail.contains("Wayland apps never reach IBus"));
            assert!(check
                .fix
                .as_deref()
                .unwrap()
                .contains("select IBus Wayland"));
            assert!(check.fix.as_deref().unwrap().contains("log out of Plasma"));
            // The automatic route comes first: setup makes the change itself.
            assert!(check
                .fix
                .as_deref()
                .unwrap()
                .starts_with("Run `wayexpand setup --apply --backend ibus`"));
        }

        let other = kwin_unconfigured_input_method(Some("Fcitx 5"));
        assert_eq!(other.state, IbusCheckState::Fail);
        assert_eq!(other.problem_id, Some("WX-KWIN-IBUS-001"));
        assert!(other.detail.contains("Fcitx 5, not IBus"));
    }

    #[test]
    fn inaccessible_kwin_status_with_helper_present_stays_unknown() {
        let check = kwin_input_method_check(None, true, None);
        assert_eq!(check.state, IbusCheckState::Unknown);
        assert_eq!(check.problem_id, Some("WX-KWIN-IBUS-001"));
    }

    #[test]
    fn kwin_active_bridge_is_required_for_a_pass() {
        let active = kwin_input_method_check(Some(true), false, None);
        let inactive = kwin_input_method_check(Some(false), true, None);
        assert_eq!(active.state, IbusCheckState::Pass);
        assert_eq!(inactive.state, IbusCheckState::Fail);
        assert_eq!(inactive.problem_id, Some("WX-KWIN-IBUS-001"));
    }

    #[test]
    fn kwin_helper_segfault_has_specific_repair_finding() {
        let check = kwin_input_method_check(None, false, Some(test_recent_crash(1234)));
        assert_eq!(check.state, IbusCheckState::Fail);
        assert_eq!(check.problem_id, Some("WX-KWIN-IBUS-002"));
        assert!(check.detail.contains("recent SIGSEGV"));
        assert!(check.detail.contains("1 recent SIGSEGV"));
        assert!(check
            .fix
            .as_deref()
            .unwrap()
            .contains("coredumpctl info 1234"));
        let fix = check.fix.as_deref().unwrap();
        assert!(fix.contains("check whether your distribution provides an IBus fix"));
        assert!(fix.contains("report the backtrace and exact package version"));
        assert!(fix.contains("log out of Plasma and back in"));
        assert!(!fix.contains("5bbe88a"));
        assert!(!fix.contains("surrounding-text crash"));

        let mut bounded_sample = test_recent_crash(4321);
        bounded_sample.crashes_seen = 20;
        let repeated = kwin_input_method_check(None, false, Some(bounded_sample));
        assert!(repeated.detail.contains("at least 20 recent SIGSEGVs"));
    }

    #[test]
    fn recovered_kwin_helper_does_not_hide_a_recent_segfault() {
        let mut crash = test_recent_crash(1234);
        crash.crashes_seen = 2;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        crash.latest_unix = Some(now.saturating_sub(4 * 60 * 60));
        let expected_age = recent_crash_age(crash.latest_unix.unwrap()).unwrap();
        let check = kwin_input_method_check(Some(true), true, Some(crash));
        assert_eq!(check.state, IbusCheckState::Warn);
        assert_eq!(check.problem_id, Some("WX-KWIN-IBUS-002"));
        assert!(check.detail.contains("2 recent SIGSEGVs"));
        assert!(check
            .detail
            .contains(&format!("most recent about {expected_age}")));
        assert!(check
            .detail
            .contains("is running again, but has crashed recently"));
        assert!(check
            .fix
            .as_deref()
            .unwrap()
            .contains("coredumpctl info 1234"));
        let fix = check.fix.as_deref().unwrap();
        assert!(fix.contains("wayexpand ibus watch --seconds 30"));
        assert!(
            fix.find("wayexpand ibus watch --seconds 30").unwrap()
                < fix.find("log out of Plasma and back in").unwrap()
        );
    }

    #[test]
    fn a_crash_followed_by_field_input_is_reported_as_recovered() {
        let telemetry = crate::telemetry::IbusTelemetry::new();
        let field = telemetry.focus_in(None);
        telemetry.content_type(Some(field), false);
        telemetry.key(Some(field), true);
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        let typed_at = reading.status.recent_fields[0].last_key_unix;
        assert!(input_observed_since(Some(&reading), Some(typed_at - 60)));
        assert!(!input_observed_since(Some(&reading), Some(typed_at)));
        // Keys counted by an engine session that began after the crash count
        // even when no retained field shows them.
        let mut aged_out = reading.clone();
        aged_out.status.recent_fields.clear();
        let started = aged_out.status.started_unix;
        assert!(input_observed_since(Some(&aged_out), Some(started - 1)));
        assert!(!input_observed_since(Some(&aged_out), Some(started)));
        aged_out.status.totals.keys = 0;
        assert!(!input_observed_since(Some(&aged_out), Some(started - 1)));
        assert!(!input_observed_since(Some(&reading), None));

        let mut crash = test_recent_crash(1234);
        crash.latest_unix = Some(typed_at - 60);
        let running = recovered_from_crash(kwin_input_method_check(Some(true), true, Some(crash)));
        assert_eq!(running.state, IbusCheckState::Pass);
        assert_eq!(running.problem_id, None);
        assert!(running.detail.contains("has recovered"));
        // A helper that is not running is never treated as recovered.
        let stopped = recovered_from_crash(kwin_input_method_check(
            None,
            false,
            Some(test_recent_crash(1)),
        ));
        assert_eq!(stopped.state, IbusCheckState::Fail);
    }

    #[test]
    fn recognized_wayland_surrounding_text_crash_is_diagnosed_separately() {
        let info = "#0 g_utf8_pointer_to_offset (libglib-2.0.so.0)\n#1 ibus-ui-gtk3\n#7 wl_display_dispatch_queue_pending (libwayland-client.so.0)";
        assert_eq!(
            ibus_helper_crash_signature_from_info(info),
            IbusHelperCrashSignature::WaylandSurroundingTextAnchor
        );

        let mut crash = test_recent_crash(1234);
        crash.signature = IbusHelperCrashSignature::WaylandSurroundingTextAnchor;
        let check = kwin_input_method_check(Some(true), true, Some(crash));
        assert!(check
            .detail
            .contains("surrounding-text anchor crash signature"));
        let fix = check.fix.as_deref().unwrap();
        assert!(fix.contains("resembles Fedora bug 2444787"));
        assert!(fix.contains(
            "check whether your distribution's IBus package includes the surrounding-text fix"
        ));

        assert_eq!(
            ibus_helper_crash_signature_from_info(
                "#0 g_utf8_pointer_to_offset (libglib-2.0.so.0)\n#1 ibus-ui-gtk3"
            ),
            IbusHelperCrashSignature::Other
        );
        assert_eq!(
            ibus_helper_crash_signature_from_info(
                "#0 wl_display_dispatch_queue_pending (libwayland-client.so.0)"
            ),
            IbusHelperCrashSignature::Other
        );
    }

    #[test]
    fn crash_package_version_is_reported_and_untrusted_values_are_rejected() {
        assert_eq!(
            coredump_package_from_info(
                "PID: 1234 (ibus-ui-gtk3)\n       Package: ibus/1.5.34~rc2-1\n"
            ),
            Some("ibus/1.5.34~rc2-1".into())
        );
        assert_eq!(
            coredump_package_from_info("Package: ibus-gtk3/1.5.34-2.fc44"),
            Some("ibus-gtk3/1.5.34-2.fc44".into())
        );
        for info in [
            "Package: other/1.2.3",
            "Package: ibus/../../other",
            "Package: ibus/",
            "not package metadata",
        ] {
            assert_eq!(coredump_package_from_info(info), None, "{info:?}");
        }

        let mut crash = test_recent_crash(1234);
        crash.package = Some("ibus/1.5.34~rc2-1".into());
        crash.signature = IbusHelperCrashSignature::WaylandSurroundingTextAnchor;
        let check = kwin_input_method_check(Some(true), true, Some(crash));
        assert!(check.detail.contains("coredump package ibus/1.5.34~rc2-1"));
    }

    #[test]
    fn recent_ibus_segv_parser_ignores_other_signals_users_and_programs() {
        let records = r#"[
            {"pid":1,"uid":1000,"sig":6,"exe":"/usr/libexec/ibus-ui-gtk3"},
            {"pid":2,"uid":1001,"sig":11,"exe":"/usr/libexec/ibus-ui-gtk3"},
            {"pid":3,"uid":1000,"sig":11,"exe":"/usr/bin/other"},
            {"pid":4,"uid":1000,"sig":11,"time":100000000,"exe":"/usr/libexec/ibus-ui-gtk3"},
            {"pid":5,"uid":1000,"sig":11,"time":200000000,"exe":"/usr/libexec/ibus-ui-gtk3"}
        ]"#;
        assert_eq!(
            recent_ibus_wayland_segv_from_json(records, 1000),
            Some(RecentIbusHelperCrash {
                pid: 5,
                crashes_seen: 2,
                latest_unix: Some(200),
                signature: IbusHelperCrashSignature::Unknown,
                package: None,
            })
        );
        assert_eq!(recent_ibus_wayland_segv_from_json("[]", 1000), None);
        assert_eq!(recent_ibus_wayland_segv_from_json("not json", 1000), None);
    }

    #[test]
    fn recent_helper_crash_age_is_reported_in_bounded_units() {
        assert_eq!(
            format_crash_age(Duration::from_secs(45)),
            "less than a minute ago"
        );
        assert_eq!(
            format_crash_age(Duration::from_secs(60 * 7)),
            "7 minutes ago"
        );
        assert_eq!(
            format_crash_age(Duration::from_secs(3_600 * 4)),
            "4 hours ago"
        );
        assert_eq!(
            format_crash_age(Duration::from_secs(86_400 * 2)),
            "2 days ago"
        );
    }

    fn test_recent_crash(pid: u32) -> RecentIbusHelperCrash {
        RecentIbusHelperCrash {
            pid,
            crashes_seen: 1,
            latest_unix: None,
            signature: IbusHelperCrashSignature::Unknown,
            package: None,
        }
    }

    #[test]
    fn coredump_query_limits_results_to_the_current_user_before_the_result_cap() {
        assert_eq!(coredump_uid_filter(1000), "COREDUMP_UID=1000");
    }

    #[test]
    fn emitted_ibus_action_is_not_mistaken_for_target_insertion_success() {
        let no_activity = target_insertion_check(None);
        assert_eq!(no_activity.state, IbusCheckState::Unknown);
        assert_eq!(no_activity.title, "Target application result");

        let telemetry = crate::telemetry::IbusTelemetry::new();
        let field = telemetry.focus_in(None);
        telemetry.expansion(Some(field));
        let reading = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        assert_eq!(
            target_insertion_check(Some(&reading)).state,
            IbusCheckState::Warn
        );
        assert_eq!(
            target_insertion_check(Some(&reading)).title,
            "Target application result"
        );

        telemetry.output_failure(Some(field));
        let failed = IbusStatusReading {
            status: telemetry.snapshot(),
            live: true,
        };
        assert_eq!(
            target_insertion_check(Some(&failed)).state,
            IbusCheckState::Fail
        );
        assert_eq!(
            target_insertion_check(Some(&failed)).title,
            "Target application result"
        );
    }

    #[test]
    fn report_readiness_follows_failures_only() {
        let report = IbusChainReport {
            desktop: IbusDesktop::Unknown,
            checks: vec![
                check("a", "a", IbusCheckState::Pass, "", None),
                check("b", "b", IbusCheckState::Warn, "", None),
            ],
            activity: None,
        };
        assert!(!report.ready());
        assert_eq!(report.operational_readiness(), IbusCheckState::Unknown);
        let mut broken = report.clone();
        broken.checks.push(check(
            "c",
            "c",
            IbusCheckState::Fail,
            "",
            Some("fix".into()),
        ));
        assert!(!broken.ready());
        assert_eq!(broken.first_failure().unwrap().id, "c");
    }
}
