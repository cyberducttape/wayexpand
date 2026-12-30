//! `wayexpand setup --backend ibus [--terminals]`: configure the IBus route
//! end to end and verify every link, so users never wire IBus by hand.
//!
//! Each step is idempotent and checks the live result rather than trusting a
//! command's exit status (`ibus engine` exits 1 after a successful switch to
//! an engine whose layout is `default`).

use crate::services::{ServiceInventory, UnitState, UserService};
use crate::setup::{enable_user_service, require_evdev_consent, run_setup_command};
use crate::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use wayexpand_backend_ibus::chain::{
    self, kwin_input_method, kwin_input_method_available, IbusCheckState, IbusDaemonProcess,
    IbusDesktop, KWIN_IBUS_INPUT_METHOD,
};
use wayexpand_process_supervisor::{configure_process_group, ChildSupervisor};

const COMPONENT_TEMPLATE: &str = include_str!("../../../desktop/wayexpand-ibus.xml");
const COMMAND_OUTPUT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_COMMAND_OUTPUT: u64 = 64 * 1024;
const MAX_COMPONENT_BYTES: u64 = 64 * 1024;
const MAX_SHARED_ENGINE_BYTES: u64 = 512 * 1024 * 1024;
const IBUS_HANDOFF_TIMEOUT: Duration = Duration::from_secs(10);
const IBUS_NON_ATOMIC_CONSENT_DETAILS: &[&str] = &[
    "IBus checks that the text before the cursor is your trigger, but deletion and insertion",
    "are separate operations. Typing, focus changes, or backend failure during output can",
    "leave interleaved or partial text. Already-sent text cannot be rolled back, and WayExpand",
    "will not retry an uncertain result. compatibility_mode = \"off\" refuses replacement.",
    "Headless tests do not certify physical-session target integrity; there is no accepted physical-session certification for this route.",
];
const TERMINAL_DROP_IN: &str = "30-terminal-apps-only.conf";
const EVDEV_OUTPUT_DROP_IN: &str = "20-output-backend.conf";
const LEGACY_PLASMA_IBUS_ENVIRONMENT_HEADER: &str =
    "# Written by `wayexpand setup --backend ibus`.";
/// Common terminal app IDs (normalized), used when `terminal_apps` is empty.
pub(crate) const DEFAULT_TERMINAL_APPS: &[&str] = &[
    "org.kde.konsole",
    // KWin reports Konsole's WM_CLASS (`konsole`) for some XWayland and
    // native-window configurations instead of its desktop-file ID above.
    "konsole",
    "org.kde.yakuake",
    "org.gnome.console",
    "org.gnome.terminal",
    "org.gnome.ptyxis",
    "com.mitchellh.ghostty",
    "kitty",
    "alacritty",
    "foot",
    "footclient",
    "org.wezfurlong.wezterm",
    "xterm",
];

/// Stable desktop IDs and KWin resource classes used by common browsers.
/// These are installed only after the user explicitly requests `--evdev-apps`;
/// custom `raw_capture_apps` lists are preserved. The exact prior built-in
/// list is migrated to include IDs used by newer distro packages.
const DEFAULT_BROWSER_APPS: &[&str] = &[
    "app_id_exact:firefox",
    // The Firefox snap (Ubuntu's default) reports this desktop ID to KWin.
    "app_id_exact:firefox_firefox",
    "app_id_exact:org.mozilla.firefox",
    "app_id_exact:chromium",
    // Ubuntu's Chromium package uses chromium-browser.desktop, while other
    // builds use chromium.desktop or org.chromium.chromium.desktop.
    "app_id_exact:chromium-browser",
    "app_id_exact:org.chromium.chromium",
    "app_id_exact:google-chrome",
    "app_id_exact:com.google.chrome",
    "app_id_exact:brave-browser",
    "app_id_exact:com.brave.browser",
    "app_id_exact:microsoft-edge",
    "app_id_exact:com.microsoft.edge",
    "app_id_exact:vivaldi-stable",
    "app_id_exact:com.vivaldi.vivaldi",
    "app_id_exact:opera",
    "app_id_exact:com.opera.opera",
];

/// Browser IDs previously seeded by `--evdev-apps`. If a configuration still
/// contains exactly this built-in list, it is safe to migrate it to the
/// expanded built-in list below: this only adds identities for the same
/// browsers the user already opted into. Any customized list is preserved.
const LEGACY_DEFAULT_BROWSER_APPS: &[&str] = &[
    "app_id_exact:firefox",
    "app_id_exact:org.mozilla.firefox",
    "app_id_exact:chromium",
    "app_id_exact:org.chromium.chromium",
    "app_id_exact:google-chrome",
    "app_id_exact:com.google.chrome",
    "app_id_exact:brave-browser",
    "app_id_exact:com.brave.browser",
    "app_id_exact:microsoft-edge",
    "app_id_exact:com.microsoft.edge",
    "app_id_exact:vivaldi-stable",
    "app_id_exact:com.vivaldi.vivaldi",
    "app_id_exact:opera",
    "app_id_exact:com.opera.opera",
];

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IbusSetupOptions {
    pub(crate) assume_yes: bool,
    /// Explicit user acceptance of IBus's verified but non-atomic replacement.
    /// This is intentionally separate from `assume_yes`.
    pub(crate) accept_non_atomic_replacement: bool,
    /// Also cover the configured terminal app list with evdev.
    pub(crate) terminals: bool,
    /// Also cover a common-browser or explicitly configured app list with a
    /// raw evdev fallback. IBus yields matcher ownership in those apps.
    pub(crate) evdev_apps: bool,
    /// The core IBus route passed the interactive target-app check in this
    /// setup invocation; terminal activation is only allowed after this.
    pub(crate) real_insertion_verified: bool,
    /// Ask for a real insertion check before committing a route trial. False
    /// means setup records a technically ready but unverified route.
    pub(crate) verify_insertion: bool,
    /// Explicit authorization to attempt the one-time privileged component
    /// registration. `--yes` does not imply this authorization.
    pub(crate) install_system_integration: bool,
}

struct PrivateStagingFile(Option<PathBuf>);

impl PrivateStagingFile {
    fn path(&self) -> &Path {
        self.0
            .as_deref()
            .expect("staging path is present until cleanup")
    }

    fn cleanup(&mut self) -> Result<()> {
        let Some(path) = self.0.as_deref() else {
            return Ok(());
        };
        match fs::remove_file(path) {
            Ok(()) => {
                self.0 = None;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.0 = None;
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for PrivateStagingFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Run `program` with a deadline and return its stdout when it succeeds.
pub(crate) fn command_output(program: &str, arguments: &[&str]) -> Option<String> {
    let (status, output) = command_output_with_status(program, arguments)?;
    status.success().then_some(output)
}

/// Return bounded stdout and the exit status. Some IBus commands print the
/// active engine successfully but exit nonzero for default-layout engines.
pub(crate) fn command_output_with_status(
    program: &str,
    arguments: &[&str],
) -> Option<(std::process::ExitStatus, String)> {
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
        let mut output = String::new();
        let _ = (&mut stdout)
            .take(MAX_COMMAND_OUTPUT)
            .read_to_string(&mut output);
        output
    });
    let deadline = Instant::now() + COMMAND_OUTPUT_TIMEOUT;
    loop {
        match supervisor.has_exited() {
            Ok(true) => break,
            Ok(false) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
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
    Some((status, output))
}

fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn step(message: &str) {
    println!("• {message}");
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The system component must never bind to one user's home directory.
pub(crate) fn component_manifest() -> String {
    let engine_path = shared_engine_path();
    COMPONENT_TEMPLATE.replace(
        "<exec>wayexpand-ibus</exec>",
        &format!(
            "<exec>{}</exec>",
            xml_escape(&engine_path.display().to_string())
        ),
    )
}

fn shared_engine_path() -> PathBuf {
    let contract: toml::Value = toml::from_str(include_str!("../../../installer-components.toml"))
        .expect("checked-in installer component contract must be valid TOML");
    PathBuf::from(
        contract["components"]["ibus"]["source_install_exec"]
            .as_str()
            .expect("IBus source_install_exec must be a string"),
    )
}

fn package_engine_path() -> PathBuf {
    let contract: toml::Value = toml::from_str(include_str!("../../../installer-components.toml"))
        .expect("checked-in installer component contract must be valid TOML");
    PathBuf::from(
        contract["components"]["ibus"]["package_install_exec_path"]
            .as_str()
            .expect("IBus package_install_exec_path must be a string"),
    )
}

fn package_engine_is_trusted() -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(package_engine_path()).is_ok_and(|metadata| {
        trusted_system_executable(
            metadata.file_type().is_file(),
            metadata.uid(),
            metadata.permissions().mode(),
        )
    })
}

/// A shared IBus manifest may launch this binary for every desktop user. Its
/// path and file must therefore be controlled by root, executable, and not
/// writable by group/other. Setup installs mode 0755, but readiness must also
/// reject a file whose permissions were weakened afterward.
fn trusted_system_executable(is_regular_file: bool, uid: u32, mode: u32) -> bool {
    is_regular_file && uid == 0 && mode & 0o111 != 0 && mode & 0o022 == 0
}

fn manifest_exec(contents: &[u8]) -> Option<&str> {
    let contents = std::str::from_utf8(contents).ok()?;
    let start = contents.find("<exec>")? + "<exec>".len();
    let end = contents[start..].find("</exec>")? + start;
    Some(contents[start..end].trim())
}

fn is_package_manifest_exec(exec: &str) -> bool {
    let contract: toml::Value = toml::from_str(include_str!("../../../installer-components.toml"))
        .expect("checked-in installer component contract must be valid TOML");
    exec == contract["components"]["ibus"]["package_install_exec"]
        .as_str()
        .expect("IBus package_install_exec must be a string")
        || exec
            == contract["components"]["ibus"]["package_install_exec_path"]
                .as_str()
                .expect("IBus package_install_exec_path must be a string")
}

fn preserve_package_registration(
    component_ok: bool,
    manifest_ok: bool,
    package_trusted: bool,
    exec: Option<&str>,
) -> bool {
    exec.is_some_and(is_package_manifest_exec) && component_ok && manifest_ok && package_trusted
}

fn preserve_shared_registration(
    component_ok: bool,
    manifest_ok: bool,
    shared_trusted: bool,
    exec: Option<&str>,
) -> bool {
    exec == shared_engine_path().to_str() && component_ok && manifest_ok && shared_trusted
}

/// Whether the shared component points at the root-owned engine copy, and
/// that copy differs from the engine in this user's installation. Setup copies
/// the engine once; a later user-level upgrade does not touch the copy, so IBus
/// would keep launching the previous build.
pub(crate) fn shared_engine_outdated() -> bool {
    let manifest_targets_shared_engine =
        fs::read(chain::component_install_directory().join("wayexpand.xml"))
            .ok()
            .is_some_and(|contents| manifest_exec(&contents) == shared_engine_path().to_str());
    manifest_targets_shared_engine
        && engine_binary()
            .is_some_and(|installed| !same_file_contents(&installed, &shared_engine_path()))
}

fn same_file_contents(left: &Path, right: &Path) -> bool {
    match (fs::read(left), fs::read(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn shared_engine_is_trusted() -> bool {
    let path = shared_engine_path();
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return false;
    };
    let Some(parent) = path.parent() else {
        return false;
    };
    let ancestors_are_trusted = std::iter::successors(Some(parent), |directory| directory.parent())
        .all(|directory| {
            fs::symlink_metadata(directory).is_ok_and(|metadata| {
                metadata.file_type().is_dir()
                    && metadata.uid() == 0
                    && metadata.permissions().mode() & 0o022 == 0
            })
        });
    trusted_system_executable(
        metadata.file_type().is_file(),
        metadata.uid(),
        metadata.permissions().mode(),
    ) && ancestors_are_trusted
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ComponentFileState {
    bytes: Vec<u8>,
    mode: u32,
    uid: u32,
    gid: u32,
    sha256: String,
}

impl ComponentFileState {
    fn read(path: &Path) -> Result<Option<Self>> {
        Self::read_limited(path, MAX_COMPONENT_BYTES)
    }

    fn read_limited(path: &Path, limit: u64) -> Result<Option<Self>> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !metadata.file_type().is_file() || metadata.len() > limit {
            bail!(
                "IBus component {} is not a regular file within the {}-byte transaction limit",
                path.display(),
                limit
            );
        }
        let bytes = fs::read(path)?;
        if bytes.len() as u64 > limit {
            bail!(
                "IBus component {} exceeds the transaction size limit",
                path.display()
            );
        }
        Ok(Some(Self {
            sha256: sha256_hex(&bytes),
            bytes,
            mode: metadata.permissions().mode() & 0o7777,
            uid: metadata.uid(),
            gid: metadata.gid(),
        }))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut output, byte| {
            let _ = write!(output, "{byte:02x}");
            output
        })
}

fn run_component_admin_command(
    privileged: bool,
    program: &str,
    arguments: &[&str],
) -> Result<std::process::ExitStatus> {
    if privileged {
        let mut elevated_arguments = Vec::with_capacity(arguments.len() + 1);
        elevated_arguments.push(program);
        elevated_arguments.extend_from_slice(arguments);
        run_setup_command("pkexec", &elevated_arguments)
    } else {
        run_setup_command(program, arguments)
    }
}

/// Check the closest existing parent, so an explicitly configured writable
/// `IBUS_COMPONENT_PATH` can be used without a privilege prompt. The ordinary
/// XDG data directory is not considered unless the running daemon selected it.
fn component_path_writable(target: &Path) -> bool {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let Some(mut parent) = target.parent() else {
        return false;
    };
    while !parent.exists() {
        let Some(ancestor) = parent.parent() else {
            return false;
        };
        parent = ancestor;
    }
    let Ok(path) = CString::new(parent.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: path is a valid NUL-terminated path; access retains no pointer.
    unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

fn current_uid_gid() -> (u32, u32) {
    // SAFETY: geteuid/getegid have no preconditions and only read process state.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

/// Journal the system-wide component file separately from the running-session
/// snapshot so setup can restore a replacement or remove a newly installed
/// manifest if later activation fails.
#[derive(Debug)]
struct ComponentInstallJournal {
    target: PathBuf,
    original: Option<ComponentFileState>,
    installed: Option<ComponentFileState>,
    install_attempted: bool,
    install_used_privilege: bool,
    installed_state_known: bool,
    missing_directories: Vec<PathBuf>,
    max_bytes: u64,
}

impl ComponentInstallJournal {
    fn capture_at(target: PathBuf) -> Result<Self> {
        Self::capture_limited(target, MAX_COMPONENT_BYTES)
    }

    fn capture_limited(target: PathBuf, max_bytes: u64) -> Result<Self> {
        let original = ComponentFileState::read_limited(&target, max_bytes)
            .with_context(|| format!("could not snapshot transaction file {}", target.display()))?;
        let mut missing_directories = Vec::new();
        let mut parent = target.parent();
        while let Some(directory) = parent {
            if directory.exists() {
                break;
            }
            missing_directories.push(directory.to_path_buf());
            parent = directory.parent();
        }
        Ok(Self {
            target,
            original: original.clone(),
            installed: original,
            install_attempted: false,
            install_used_privilege: false,
            installed_state_known: true,
            missing_directories,
            max_bytes,
        })
    }

    fn capture() -> Result<Self> {
        Self::capture_at(chain::component_install_directory().join("wayexpand.xml"))
    }

    fn observe_after_install(&mut self) -> Result<()> {
        self.installed_state_known = false;
        self.installed = ComponentFileState::read_limited(&self.target, self.max_bytes)?;
        self.installed_state_known = true;
        Ok(())
    }

    fn restore(&self) -> Result<bool> {
        if !self.install_attempted {
            return Ok(false);
        }
        let current = ComponentFileState::read_limited(&self.target, self.max_bytes)?;
        let file_changed = self.installed != self.original || current != self.original;
        if file_changed {
            if !self.installed_state_known || current != self.installed {
                bail!(
                    "IBus component {} changed after setup; leaving the newer file untouched",
                    self.target.display()
                );
            }
            if let Some(original) = &self.original {
                let mut staged =
                    write_private_staging_file("ibus-component-restore", &original.bytes)?;
                let mode = format!("{:o}", original.mode);
                let uid = original.uid.to_string();
                let gid = original.gid.to_string();
                let target = self.target.display().to_string();
                let staged_arg = staged.path().display().to_string();
                let result = run_component_admin_command(
                    self.install_used_privilege,
                    "/usr/bin/install",
                    &[
                        "-D",
                        "-o",
                        &uid,
                        "-g",
                        &gid,
                        "-m",
                        &mode,
                        &staged_arg,
                        &target,
                    ],
                );
                let cleanup = staged.cleanup();
                let status = result.context(
                    "could not restore the original IBus component through the administrator prompt",
                )?;
                cleanup.context("could not remove the private staged IBus component backup")?;
                if !status.success() {
                    bail!("administrator command did not restore the original IBus component (exit {status})");
                }
                if ComponentFileState::read_limited(&self.target, self.max_bytes)?.as_ref()
                    != Some(original)
                {
                    bail!("restored IBus component did not match its recorded SHA-256 and mode");
                }
            } else {
                let target = self.target.display().to_string();
                let status = run_component_admin_command(
                    self.install_used_privilege,
                    "/usr/bin/rm",
                    &["-f", "--", &target],
                )
                .context("could not remove the IBus component installed by this setup")?;
                if !status.success() {
                    bail!(
                        "administrator command did not remove the IBus component (exit {status})"
                    );
                }
                if ComponentFileState::read_limited(&self.target, self.max_bytes)?.is_some() {
                    bail!("the IBus component remains after the removal command");
                }
            }
        }
        let mut directories_removed = false;
        for directory in &self.missing_directories {
            if !directory.exists() {
                continue;
            }
            let path = directory.display().to_string();
            let status = run_component_admin_command(
                self.install_used_privilege,
                "/usr/bin/rmdir",
                &["--", &path],
            )
            .context("could not remove an empty system directory created during setup")?;
            if !status.success() {
                bail!("setup-created system directory {} is not empty or could not be removed; leaving it intact", directory.display());
            }
            directories_removed = true;
        }
        Ok(file_changed || directories_removed)
    }
}

#[derive(Debug)]
struct PreparedFileJournal {
    target: PathBuf,
    original: Option<ComponentFileState>,
    written: Option<ComponentFileState>,
    attempted: bool,
    written_state_known: bool,
    created_directories: Vec<PathBuf>,
}

impl PreparedFileJournal {
    fn capture(target: PathBuf) -> Result<Self> {
        let original = ComponentFileState::read(&target)
            .with_context(|| format!("could not snapshot prepared file {}", target.display()))?;
        Ok(Self {
            target,
            original: original.clone(),
            written: original,
            attempted: false,
            written_state_known: true,
            created_directories: Vec::new(),
        })
    }

    fn write(&mut self, contents: &[u8]) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let parent = self
            .target
            .parent()
            .ok_or_else(|| anyhow::anyhow!("prepared file has no parent directory"))?;
        let mut missing = Vec::new();
        let mut current = parent;
        while !current.exists() {
            missing.push(current.to_path_buf());
            current = current
                .parent()
                .ok_or_else(|| anyhow::anyhow!("prepared file has no existing ancestor"))?;
        }
        self.attempted = true;
        for directory in missing.iter().rev() {
            match fs::create_dir(directory) {
                Ok(()) => self.created_directories.push(directory.clone()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if !fs::symlink_metadata(directory)?.file_type().is_dir() {
                        bail!(
                            "prepared path ancestor {} is not a directory",
                            directory.display()
                        );
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        let staged = parent.join(format!(
            ".wayexpand-setup-{}-{}.tmp",
            std::process::id(),
            self.target
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("dropin")
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&staged)?;
        if let Err(error) = file.write_all(contents).and_then(|()| file.sync_all()) {
            let _ = fs::remove_file(&staged);
            self.written = ComponentFileState::read(&self.target)?;
            return Err(error.into());
        }
        self.written_state_known = false;
        if let Err(error) = fs::rename(&staged, &self.target) {
            let _ = fs::remove_file(&staged);
            self.written = ComponentFileState::read(&self.target)?;
            self.written_state_known = true;
            return Err(error.into());
        }
        fs::File::open(parent)?.sync_all()?;
        self.written = ComponentFileState::read(&self.target)?;
        self.written_state_known = true;
        Ok(())
    }

    /// Remove a captured file as part of a setup transaction. The file must
    /// still match the captured revision; a concurrent replacement is never
    /// deleted. `restore()` can then put the original bytes back on failure.
    fn remove(&mut self) -> Result<bool> {
        let Some(original) = self.original.as_ref() else {
            return Ok(false);
        };
        let current = ComponentFileState::read(&self.target)?;
        if current.as_ref() != Some(original) {
            bail!(
                "file {} changed after setup captured it; leaving the newer file untouched",
                self.target.display()
            );
        }
        self.attempted = true;
        if let Err(error) = fs::remove_file(&self.target) {
            self.written = ComponentFileState::read(&self.target)?;
            self.written_state_known = true;
            return Err(error).context("could not remove the captured setup file");
        }
        self.written_state_known = false;
        self.written = ComponentFileState::read(&self.target)?;
        self.written_state_known = true;
        fs::File::open(self.target.parent().expect("captured file has parent"))?.sync_all()?;
        Ok(true)
    }

    fn remove_if_original_bytes_match(&mut self, expected: &[u8]) -> Result<bool> {
        if self
            .original
            .as_ref()
            .is_none_or(|original| original.bytes != expected)
        {
            return Ok(false);
        }
        self.remove()
    }

    fn restore(&self) -> Result<bool> {
        if !self.attempted {
            return Ok(false);
        }
        if !self.written_state_known {
            bail!(
                "could not establish the installed state of prepared file {}; leaving it untouched",
                self.target.display()
            );
        }
        let mut restored = false;
        if self.written != self.original && ComponentFileState::read(&self.target)? != self.written
        {
            bail!(
                "prepared file {} changed after setup; leaving the newer file untouched",
                self.target.display()
            );
        }
        if self.written != self.original {
            if let Some(original) = &self.original {
                let parent = self.target.parent().expect("captured target has parent");
                let staged = parent.join(format!(
                    ".wayexpand-rollback-{}-{}.tmp",
                    std::process::id(),
                    self.target
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("dropin")
                ));
                use std::os::unix::fs::OpenOptionsExt;
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(original.mode)
                    .open(&staged)?;
                fs::set_permissions(&staged, fs::Permissions::from_mode(original.mode))?;
                if let Err(error) = file
                    .write_all(&original.bytes)
                    .and_then(|()| file.sync_all())
                {
                    let _ = fs::remove_file(&staged);
                    return Err(error.into());
                }
                if let Err(error) = fs::rename(&staged, &self.target) {
                    let _ = fs::remove_file(&staged);
                    return Err(error.into());
                }
                fs::File::open(parent)?.sync_all()?;
                restore_file_owner(&self.target, original.uid, original.gid)?;
                if ComponentFileState::read(&self.target)?.as_ref() != Some(original) {
                    bail!("prepared file restoration did not match its original hash and mode");
                }
            } else {
                fs::remove_file(&self.target)?;
                if let Some(parent) = self.target.parent() {
                    fs::File::open(parent)?.sync_all()?;
                }
            }
            restored = true;
        }
        for directory in self.created_directories.iter().rev() {
            match fs::remove_dir(directory) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
                    bail!(
                        "setup-created directory {} is no longer empty; leaving it intact",
                        directory.display()
                    );
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(restored || !self.created_directories.is_empty())
    }
}

/// The obsolete Plasma login file and the matching values in systemd's user
/// manager are one setup change. Capture both before touching either so an
/// ordinary setup failure cannot leave Plasma with only half of the cleanup.
#[derive(Debug)]
struct LegacyPlasmaEnvironmentJournal {
    file: PreparedFileJournal,
    manager_values: BTreeMap<String, String>,
    manager_unset_attempted: bool,
}

impl LegacyPlasmaEnvironmentJournal {
    fn capture() -> Result<Option<Self>> {
        if IbusDesktop::detect() != IbusDesktop::KdeWayland {
            return Ok(None);
        }
        let Some(path) = plasma_ibus_environment_path() else {
            return Ok(None);
        };
        let Some(original) = ComponentFileState::read(&path)? else {
            return Ok(None);
        };
        if original.bytes.len() > 8 * 1024 || !is_legacy_plasma_ibus_environment(&original.bytes) {
            return Ok(None);
        }
        let manager = crate::setup_service::read_manager_environment()
            .context("could not snapshot the systemd environment before removing the old Plasma IBus settings")?;
        let manager_values = [
            ("GTK_IM_MODULE", "ibus"),
            ("QT_IM_MODULE", "ibus"),
            ("XMODIFIERS", "@im=ibus"),
        ]
        .into_iter()
        .filter_map(|(name, expected)| {
            manager
                .get(name)
                .filter(|value| value.as_str() == expected)
                .map(|value| (name.to_owned(), value.clone()))
        })
        .collect();
        Ok(Some(Self {
            file: PreparedFileJournal::capture(path)?,
            manager_values,
            manager_unset_attempted: false,
        }))
    }

    fn apply(&mut self) -> Result<bool> {
        let file_removed = self.file.remove()?;
        if !self.manager_values.is_empty() {
            self.manager_unset_attempted = true;
            let mut arguments = vec!["--user", "unset-environment"];
            arguments.extend(self.manager_values.keys().map(String::as_str));
            let status = run_setup_command("systemctl", &arguments)?;
            if !status.success() {
                bail!("the obsolete Plasma IBus login file was removed, but systemd could not clear its matching session values");
            }
        }
        Ok(file_removed || !self.manager_values.is_empty())
    }

    fn rollback(&mut self) -> Result<Vec<String>> {
        let mut restored = Vec::new();
        let mut failures = Vec::new();
        if let Err(error) = self.file.restore() {
            failures.push(format!("legacy Plasma IBus environment file: {error}"));
        } else if self.file.attempted {
            restored.push("legacy Plasma IBus environment file".to_owned());
        }
        if self.manager_unset_attempted {
            match crate::setup_service::read_manager_environment() {
                Ok(current) => {
                    let mut restore = Vec::new();
                    for (name, original) in &self.manager_values {
                        match current.get(name) {
                            Some(value) if value == original => {}
                            None => restore.push(format!("{name}={original}")),
                            Some(_) => failures.push(format!(
                                "systemd {name} changed after setup; leaving the newer value untouched"
                            )),
                        }
                    }
                    if !restore.is_empty() {
                        let mut arguments = vec!["--user", "set-environment"];
                        arguments.extend(restore.iter().map(String::as_str));
                        match run_setup_command("systemctl", &arguments) {
                            Ok(status) if status.success() => {
                                restored.push("systemd Plasma IBus environment values".into());
                            }
                            Ok(status) => failures.push(format!(
                                "systemd could not restore Plasma IBus environment values (exit {status})"
                            )),
                            Err(error) => failures.push(format!(
                                "systemd could not restore Plasma IBus environment values: {error}"
                            )),
                        }
                    }
                }
                Err(error) => failures.push(format!(
                    "could not inspect systemd environment during Plasma rollback: {error}"
                )),
            }
        }
        if failures.is_empty() {
            Ok(restored)
        } else {
            bail!("{}", failures.join("; "))
        }
    }
}

fn restore_file_owner(path: &Path, uid: u32, gid: u32) -> Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let current = fs::symlink_metadata(path)?;
    if current.uid() == uid && current.gid() == gid {
        return Ok(());
    }
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| anyhow::anyhow!("file path contains a NUL byte"))?;
    // SAFETY: `path` is a valid NUL-terminated path and chown retains no pointers.
    if unsafe { libc::chown(path.as_ptr(), uid, gid) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn write_private_staging_file(prefix: &str, bytes: &[u8]) -> Result<PrivateStagingFile> {
    use std::os::unix::fs::OpenOptionsExt;
    let runtime = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| anyhow::anyhow!("XDG_RUNTIME_DIR is not set"))?;
    let path = runtime.join(format!("wayexpand-{prefix}-{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("could not create private staging file {}", path.display()))?;
    if let Err(error) = file.write_all(bytes) {
        let _ = fs::remove_file(&path);
        return Err(error.into());
    }
    Ok(PrivateStagingFile(Some(path)))
}

/// The installed engine, found as every WayExpand program is found: beside
/// this CLI first, so setup registers the engine of its own build.
fn engine_binary() -> Option<PathBuf> {
    wayexpand_core::find_wayexpand_executable("wayexpand-ibus")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StaleEngineProcess {
    pub(crate) pid: i32,
    pub(crate) executable: PathBuf,
}

/// Find this user's WayExpand IBus engine processes that still map an older
/// engine executable. IBus owns these processes, so restarting a WayExpand
/// systemd unit cannot refresh them.
pub(crate) fn stale_engine_processes() -> Vec<StaleEngineProcess> {
    let Some(installed) = engine_binary().and_then(|path| fs::canonicalize(path).ok()) else {
        return Vec::new();
    };
    // The shared component launches a root-owned copy of the engine. A copy
    // with the installed engine's contents is current, not stale: stopping
    // it would only make IBus start the same binary again.
    let shared = shared_engine_path();
    let current_shared = same_file_contents(&installed, &shared).then_some(shared);
    stale_engine_processes_at(
        Path::new("/proc"),
        unsafe { libc::geteuid() },
        &installed,
        current_shared.as_deref(),
    )
}

fn stale_engine_processes_at(
    proc_root: &Path,
    uid: u32,
    installed: &Path,
    current_shared: Option<&Path>,
) -> Vec<StaleEngineProcess> {
    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut processes: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<i32>().ok()?;
            let proc_dir = entry.path();
            let owned = fs::metadata(&proc_dir)
                .is_ok_and(|metadata| std::os::unix::fs::MetadataExt::uid(&metadata) == uid);
            if !owned {
                return None;
            }
            let executable = fs::read_link(proc_dir.join("exe")).ok()?;
            // `comm` is useful, but can differ from argv[0] when an IBus
            // launcher or wrapper starts the engine. Check all three kernel
            // views so the upgrade report still identifies the process that
            // IBus must restart.
            let comm_matches = fs::read_to_string(proc_dir.join("comm"))
                .is_ok_and(|comm| comm.trim() == "wayexpand-ibus");
            let exe_matches = executable
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == "wayexpand-ibus" || name == "wayexpand-ibus (deleted)");
            let argv_matches = fs::read(proc_dir.join("cmdline"))
                .ok()
                .and_then(|cmdline| {
                    cmdline
                        .split(|byte| *byte == 0)
                        .find(|argument| !argument.is_empty())
                        .map(|argument| {
                            argument
                                .rsplit(|byte| *byte == b'/')
                                .next()
                                .is_some_and(|name| name == b"wayexpand-ibus")
                        })
                })
                .unwrap_or(false);
            if !(comm_matches || exe_matches || argv_matches) {
                return None;
            }
            (executable != installed && Some(executable.as_path()) != current_shared)
                .then_some(StaleEngineProcess { pid, executable })
        })
        .collect();
    processes.sort_by_key(|process| process.pid);
    processes
}

/// Install the component where the running ibus-daemon reads components.
/// Writing there needs administrator rights, so this asks through pkexec.
fn install_component(
    journal: &mut ComponentInstallJournal,
    engine_journal: &mut ComponentInstallJournal,
    options: IbusSetupOptions,
) -> Result<()> {
    let report = chain::diagnose();
    let component_ok = report
        .check("component")
        .is_some_and(|check| check.state == IbusCheckState::Pass);
    let manifest_ok = report
        .check("manifest")
        .is_some_and(|check| check.state == IbusCheckState::Pass);
    let original_exec = journal
        .original
        .as_ref()
        .and_then(|state| manifest_exec(&state.bytes))
        .map(str::to_owned);
    if original_exec
        .as_deref()
        .is_some_and(is_package_manifest_exec)
    {
        // Distribution packages own this registration. A per-user source
        // install must never replace the package's shared executable mapping.
        if preserve_package_registration(
            component_ok,
            manifest_ok,
            package_engine_is_trusted(),
            original_exec.as_deref(),
        ) {
            step("The distribution-owned IBus component and engine are already valid; preserving them");
            return Ok(());
        }
        bail!("WX-IBUS-PACKAGE-001: the distribution-owned IBus component is present but its engine is unavailable or untrusted. Repair or reinstall WayExpand with the package manager; a per-user source install will not replace the shared package registration.");
    }
    let shared_registration = preserve_shared_registration(
        component_ok,
        manifest_ok,
        shared_engine_is_trusted(),
        original_exec.as_deref(),
    );
    let refresh_shared_engine = shared_registration && shared_engine_outdated();
    if shared_registration && !refresh_shared_engine {
        step("The shared IBus component and engine are already valid; preserving the system-wide registration");
        return Ok(());
    }
    if refresh_shared_engine {
        step(&format!(
            "The shared IBus engine at {} is from a different build than this installation; refreshing it",
            shared_engine_path().display()
        ));
    }
    if component_ok && manifest_ok && journal.original.is_none() {
        step("The IBus component is installed where IBus reads it");
        return Ok(());
    }
    let engine = engine_binary().ok_or_else(|| {
        anyhow::anyhow!("the `wayexpand-ibus` engine is not installed; reinstall WayExpand")
    })?;
    let (uid, gid) = current_uid_gid();
    let original_has_other_owner = journal
        .original
        .as_ref()
        .is_some_and(|original| original.uid != uid || original.gid != gid);
    let engine_has_other_owner = engine_journal
        .original
        .as_ref()
        .is_some_and(|original| original.uid != uid || original.gid != gid);
    let privileged = !component_path_writable(&journal.target)
        || !component_path_writable(&engine_journal.target)
        || original_has_other_owner
        || engine_has_other_owner;
    if privileged && !executable_on_path("pkexec") {
        bail!("WX-IBUS-AUTH-001: no `pkexec` desktop authorization helper is available. WayExpand cannot register the system IBus component nonprivileged because the running IBus daemon does not read the ordinary per-user component directory. Install WayExpand with your distribution package manager, restore `pkexec` and its desktop authorization agent, or choose another supported input route. You can safely retry with `wayexpand setup --backend ibus --install-system-integration` after that is resolved.");
    }
    let system_install_consent = if !privileged {
        step(&format!(
            "The configured IBus component directory {} is writable by this user; registering without administrator privileges",
            journal.target.parent().unwrap_or(&journal.target).display()
        ));
        true
    } else if options.install_system_integration {
        true
    } else if options.assume_yes && refresh_shared_engine {
        bail!("WX-IBUS-INTEGRATION-CONSENT: the shared IBus engine is from a different build than this installation, so IBus would keep running the old engine. `--yes` does not authorize a system-wide change. Rerun `wayexpand setup --backend ibus --install-system-integration` to refresh it.");
    } else if options.assume_yes {
        bail!("WX-IBUS-INTEGRATION-CONSENT: the IBus manifest is not registered. `--yes` does not authorize a system-wide integration change. Review the plan, then rerun `wayexpand setup --backend ibus --install-system-integration`, or install WayExpand through your distribution package manager.");
    } else {
        println!("WayExpand IBus installation plan:");
        println!("  - Application files remain in your user installation.");
        println!(
            "  - IBus must read a component manifest from {}.",
            journal.target.display()
        );
        println!("  - The shared engine executable will be installed at {}; the manifest will not refer to your home directory.", shared_engine_path().display());
        println!("  - Registering it requires a one-time administrator authorization.");
        if original_has_other_owner {
            println!("  - The existing manifest is owned by another account; authorization also preserves its original ownership during rollback.");
        }
        println!("  - No keyboard permissions or replacement consent are granted by this step.");
        println!("Alternative: install the distribution package (which owns the manifest) or choose another supported input route.");
        prompt_yes_no(
            "Install the IBus integration now using the desktop authorization prompt? [y/N] ",
            false,
        )?
    };
    if !system_install_consent {
        bail!("IBus integration was not installed. No session activation was attempted; rerun `wayexpand setup --backend ibus --install-system-integration` when ready, or use a distribution package/another input route.");
    }
    journal.install_used_privilege = privileged;
    engine_journal.install_used_privilege = privileged;
    let manifest = component_manifest();
    let engine_metadata = fs::metadata(&engine)?;
    if !engine_metadata.is_file()
        || engine_metadata.len() > MAX_SHARED_ENGINE_BYTES
        || engine_metadata.permissions().mode() & 0o111 == 0
    {
        bail!("the current wayexpand-ibus executable is not a regular executable within the shared-engine size limit");
    }
    let engine_contents = fs::read(&engine)?;
    let mut staged_engine = write_private_staging_file("ibus-engine", &engine_contents)?;
    let engine_target_arg = engine_journal.target.display().to_string();
    let staged_engine_arg = staged_engine.path().display().to_string();
    engine_journal.install_attempted = true;
    let engine_result = run_component_admin_command(
        privileged,
        "/usr/bin/install",
        &["-D", "-m", "0755", &staged_engine_arg, &engine_target_arg],
    );
    let engine_observation = engine_journal.observe_after_install();
    let engine_cleanup = staged_engine.cleanup();
    let engine_status = engine_result.map_err(|error| {
        if privileged {
            anyhow::anyhow!(
                "WX-IBUS-AUTH-001: could not install the shared IBus engine executable through the desktop authorization helper; check that a Polkit authentication agent is available and retry `wayexpand setup --backend ibus --install-system-integration` ({error:#})"
            )
        } else {
            error.context("could not install the shared IBus engine executable")
        }
    })?;
    engine_cleanup.context("could not remove the staged shared IBus engine")?;
    engine_observation.context("could not verify the shared IBus engine")?;
    if !engine_status.success() {
        bail!(
            "WX-IBUS-AUTH-002: installing the shared IBus engine at {} did not complete (authorization may have been denied or the destination may be unwritable); setup will roll back. Retry `wayexpand setup --backend ibus --install-system-integration` after resolving authorization, or install the distribution package",
            engine_journal.target.display(),
        );
    }
    let source_engine_hash = sha256_hex(&engine_contents);
    if engine_journal.installed.as_ref().is_none_or(|state| {
        state.sha256 != source_engine_hash || state.mode & 0o111 == 0 || state.uid != 0
    }) {
        bail!(
            "the shared IBus engine did not match the installed user binary or is not root-owned"
        );
    }
    let mut staged = write_private_staging_file("ibus-component", manifest.as_bytes())?;
    step(&format!(
        "Installing the IBus component to {} (IBus never reads per-user component folders; you will be asked for an administrator password)",
        journal.target.display()
    ));
    let staged_arg = staged.path().display().to_string();
    let target_arg = journal.target.display().to_string();
    journal.install_attempted = true;
    let result = run_component_admin_command(
        privileged,
        "/usr/bin/install",
        &["-D", "-m", "0644", &staged_arg, &target_arg],
    );
    let observation = journal.observe_after_install();
    let cleanup = staged.cleanup();
    let status = result.context(if privileged { "could not start IBus component registration through the desktop authorization helper. Check that a polkit authentication agent is running, then retry `wayexpand setup --backend ibus --install-system-integration`; alternatively install the distribution package or select another input route" } else { "could not register the IBus component in the configured user-writable component directory" })?;
    cleanup.context("could not remove the private staged IBus component manifest")?;
    observation.context("could not verify the IBus component after installation")?;
    if !status.success() {
        bail!("WX-IBUS-AUTH-002: IBus component registration did not complete (authorization may have been denied, or {} may be read-only). Setup will roll back any partial file change. Retry with `wayexpand setup --backend ibus --install-system-integration` after resolving authorization, or install the distribution package/use another input route", journal.target.display());
    }
    let installed = journal.installed.as_ref().ok_or_else(|| {
        anyhow::anyhow!("the administrator command succeeded but the IBus component is missing")
    })?;
    if installed.sha256 != sha256_hex(manifest.as_bytes()) || installed.mode & 0o777 != 0o644 {
        bail!("the installed IBus component did not match the requested manifest hash and mode");
    }
    Ok(())
}

fn executable_on_path(program: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|directory| {
            let candidate = directory.join(program);
            fs::metadata(candidate).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
    })
}

/// On KDE Plasma Wayland, make KWin launch IBus as its input method; only
/// then do Wayland apps send keys to IBus.
fn route_kde_to_ibus(snapshot: &mut SessionSnapshot) -> Result<()> {
    let configured =
        kwin_input_method().is_some_and(|value| value.to_ascii_lowercase().contains("ibus"));
    if configured && kwin_input_method_available() == Some(true) {
        step("KWin already sends input to IBus");
        return Ok(());
    }
    if !Path::new(KWIN_IBUS_INPUT_METHOD).exists() {
        bail!(
            "{KWIN_IBUS_INPUT_METHOD} is missing; install the IBus GTK 3 panel (for example the `ibus-gtk3` package) and rerun setup"
        );
    }
    // A hand-started ibus-daemon has no Wayland input-method connection and
    // would keep KWin's own instance from starting.
    if let Some(daemon) = IbusDaemonProcess::find() {
        if !chain::started_by(daemon.pid, "kwin_wayland") {
            step("Stopping an ibus-daemon that was not started by KWin");
            let _ = run_setup_command("ibus", &["exit"]);
            wait_until(Duration::from_secs(5), || {
                IbusDaemonProcess::find().is_none()
            });
        }
    }
    step("Setting KWin's Virtual Keyboard to IBus Wayland");
    // KWin applies the setting from a change notification, and
    // kwriteconfig6 sends none when the stored value is unchanged.
    let kwriteconfig = kwriteconfig().ok_or_else(|| anyhow::anyhow!("kwriteconfig6 is not installed; set System Settings → Keyboard → Virtual Keyboard → \"IBus Wayland\" yourself, then rerun setup"))?;
    snapshot.kwin_input_method = Some(kwin_input_method());
    let base = KWIN_INPUT_METHOD_KEY;
    let mut delete = base.to_vec();
    delete.push("--delete");
    let _ = run_setup_command(kwriteconfig, &delete);
    let mut write = base.to_vec();
    write.push(KWIN_IBUS_INPUT_METHOD);
    if !run_setup_command(kwriteconfig, &write).is_ok_and(|status| status.success()) {
        bail!("could not update kwinrc; set System Settings → Keyboard → Virtual Keyboard → \"IBus Wayland\" yourself");
    }
    if !wait_until(Duration::from_secs(15), || {
        kwin_input_method_available() == Some(true) && IbusDaemonProcess::find().is_some()
    }) {
        bail!("KWin did not start IBus; reselect \"IBus Wayland\" in System Settings → Keyboard → Virtual Keyboard, or log out and back in, then rerun setup");
    }
    Ok(())
}

/// After an upgrade IBus keeps running the old engine binary. Stop engine
/// processes that do not run the installed binary, so selecting the engine
/// starts the current one.
fn restart_stale_engine() {
    for process in stale_engine_processes() {
        step("Stopping an IBus engine from an older installation");
        unsafe {
            libc::kill(process.pid, libc::SIGTERM);
        }
    }
}

/// Parse `gsettings get` output for a string list such as `['a', 'b']` or
/// `@as []`.
pub(crate) fn parse_string_list(output: &str) -> Option<Vec<String>> {
    let trimmed = output.trim().trim_start_matches("@as").trim();
    let inner = trimmed.strip_prefix('[')?.strip_suffix(']')?;
    if inner.trim().is_empty() {
        return Some(Vec::new());
    }
    inner
        .split(',')
        .map(|item| {
            let item = item.trim();
            item.strip_prefix('\'')
                .and_then(|item| item.strip_suffix('\''))
                .map(str::to_owned)
        })
        .collect()
}

pub(crate) fn format_string_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|item| format!("'{item}'")).collect();
    format!("[{}]", quoted.join(", "))
}

/// Add WayExpand to IBus' input methods only when the transaction captured
/// the original setting; verify the update so rollback has a known baseline.
fn add_to_preload_engines(
    original: Option<&str>,
    changed_value: &mut Option<String>,
) -> Result<()> {
    if original.is_none() {
        step("Leaving the IBus preload list unchanged because its original value could not be captured");
        return Ok(());
    }
    let Some(output) = command_output(
        "gsettings",
        &["get", "org.freedesktop.ibus.general", "preload-engines"],
    ) else {
        bail!("could not reread IBus' input-method list; refusing an unjournaled change");
    };
    let Some(mut engines) = parse_string_list(&output) else {
        bail!("IBus returned an invalid preload-engine list; refusing to change it");
    };
    if engines.iter().any(|engine| engine == "wayexpand") {
        return Ok(());
    }
    if engines.is_empty() {
        // An empty list means "the default keyboard"; keep one so switching
        // away from WayExpand still leaves a plain keyboard layout.
        engines.push("xkb:us::eng".into());
    }
    engines.push("wayexpand".into());
    let intended_raw = format_string_list(&engines);
    // Mark the attempted value before invoking gsettings. A failed process or
    // lost reply can still have applied the setting, so rollback must know
    // what value it may safely undo.
    *changed_value = Some(intended_raw.clone());
    step("Adding WayExpand to IBus' input methods");
    let status = run_setup_command(
        "gsettings",
        &[
            "set",
            "org.freedesktop.ibus.general",
            "preload-engines",
            &intended_raw,
        ],
    )?;
    if !status.success() {
        bail!("gsettings failed to update IBus' preload-engine list");
    }
    let verified_raw = command_output(
        "gsettings",
        &["get", "org.freedesktop.ibus.general", "preload-engines"],
    )
    .ok_or_else(|| anyhow::anyhow!("could not verify the updated IBus preload-engine list"))?;
    let verified = parse_string_list(&verified_raw)
        .ok_or_else(|| anyhow::anyhow!("IBus returned an invalid updated preload-engine list"))?;
    if verified != engines {
        bail!("IBus did not retain the updated preload-engine list");
    }
    *changed_value = Some(verified_raw.trim().to_owned());
    Ok(())
}

fn service_active(service: &str) -> bool {
    run_setup_command("systemctl", &["--user", "is-active", "--quiet", service])
        .is_ok_and(|status| status.success())
}

pub(crate) fn companion_readiness(
    service: UserService,
    status: &serde_json::Value,
) -> crate::setup_service::RouteReadiness {
    companion_readiness_with_backend(service, status, "libei")
}

fn companion_readiness_with_backend(
    service: UserService,
    status: &serde_json::Value,
    expected_backend: &str,
) -> crate::setup_service::RouteReadiness {
    use crate::setup_service::RouteReadiness;

    let waiting = |reason: String| RouteReadiness::Waiting {
        reason,
        authorization_required: false,
    };
    let blocked = |reason: String| RouteReadiness::ConnectedButBlocked {
        reason,
        remediation:
            "run `wayexpand status --json` and resolve the reported service or configuration issue"
                .into(),
    };
    let expected_source = match service {
        UserService::Evdev => "evdev",
        UserService::Control => "stdin",
        UserService::InputMethod => return blocked("IBus is not a companion service".into()),
    };
    let field = |name: &str| status.get(name).and_then(serde_json::Value::as_str);
    if !crate::doctor::status::status_schema_compatible(status) {
        return waiting("daemon status schema is incompatible".into());
    }
    if !crate::doctor::status::daemon_build_matches(field("daemon_commit"), field("daemon_version"))
    {
        return waiting("daemon build identity does not match the setup CLI".into());
    }
    if field("source") != Some(expected_source) {
        return waiting(format!(
            "expected source {expected_source}, found {:?}",
            field("source")
        ));
    }
    if field("backend") != Some(expected_backend) {
        return waiting(format!(
            "expected {expected_backend} output, found {:?}",
            field("backend")
        ));
    }
    if field("config_state") != Some("ok")
        || status
            .get("config_generation")
            .and_then(serde_json::Value::as_u64)
            .is_none_or(|generation| generation == 0)
        || field("config_active_path") != Some(default_config_path().to_string_lossy().as_ref())
    {
        return waiting("expected configuration is not loaded and healthy".into());
    }
    if field("output_connection_state") != Some("connected") || field("output_health") != Some("ok")
    {
        return waiting("libei output is not operational".into());
    }
    match service {
        UserService::Evdev => {
            if field("state") != Some("connected")
                || status.get("route_available") != Some(&serde_json::Value::Bool(true))
                || field("input_connection_state") != Some("connected")
            {
                return waiting("evdev capture or output route is not operational".into());
            }
            let scoped = status.get("terminal_apps_only") == Some(&serde_json::Value::Bool(true))
                || (status.get("raw_capture_fallback_enabled")
                    == Some(&serde_json::Value::Bool(true))
                    && status
                        .get("raw_capture_app_count")
                        .and_then(serde_json::Value::as_u64)
                        .is_some_and(|count| count > 0));
            if !scoped {
                return blocked(
                    "the evdev companion is not restricted to its configured application scope"
                        .into(),
                );
            }
            if status.get("matching_available") == Some(&serde_json::Value::Bool(true)) {
                return RouteReadiness::Ready {
                    matching_note: None,
                };
            }
            let reason = field("matching_unavailable_reason").unwrap_or("unknown");
            if matches!(
                reason,
                "application_scope_unknown" | "application_scope_denied"
            ) {
                return RouteReadiness::AwaitingCompatibleApplication {
                    reason: if reason == "application_scope_unknown" {
                        "the focused application's identity is not available".into()
                    } else {
                        "the focused application is outside the configured application scope".into()
                    },
                };
            }
            if reason == "profile_assignments_unavailable" {
                return blocked("the application profile assignment file cannot be read, so matching is paused in every application; run `wayexpand profile reset-assignments`".into());
            }
            blocked(format!("evdev matching is unavailable ({reason})"))
        }
        UserService::Control if field("state") != Some("running") => {
            waiting("control service is not running".into())
        }
        _ => RouteReadiness::Ready {
            matching_note: None,
        },
    }
}

#[cfg(test)]
pub(crate) fn companion_readiness_error(
    service: UserService,
    status: &serde_json::Value,
) -> Option<String> {
    use crate::setup_service::RouteReadiness;
    match companion_readiness(service, status) {
        RouteReadiness::Ready { .. } | RouteReadiness::AwaitingCompatibleApplication { .. } => None,
        RouteReadiness::ConnectedButBlocked { reason, .. }
        | RouteReadiness::Waiting { reason, .. } => Some(reason),
    }
}

#[cfg(test)]
pub(crate) fn companion_readiness_error_for_backend(
    service: UserService,
    status: &serde_json::Value,
    expected_backend: &str,
) -> Option<String> {
    use crate::setup_service::RouteReadiness;
    match companion_readiness_with_backend(service, status, expected_backend) {
        RouteReadiness::Ready { .. } | RouteReadiness::AwaitingCompatibleApplication { .. } => None,
        RouteReadiness::ConnectedButBlocked { reason, .. }
        | RouteReadiness::Waiting { reason, .. } => Some(reason),
    }
}

/// Verify the IBus capture side independently of any output companion. The
/// first real-application expansion remains an explicit user test; this only
/// requires a registered, selected, live engine on a healthy configuration.
pub(crate) fn ibus_engine_readiness_error(
    report: &wayexpand_backend_ibus::chain::IbusChainReport,
) -> Option<String> {
    use wayexpand_backend_ibus::chain::{IbusCheckState, IbusDesktop};

    let Some(engine) = report.activity.as_ref().filter(|reading| reading.live) else {
        return Some("the selected IBus engine has no live process identity".into());
    };
    if engine.status.build_commit.as_deref() != Some(crate::build_info::COMMIT)
        || engine.status.build_version.as_deref() != Some(crate::build_info::VERSION)
    {
        return Some(
            "the selected IBus engine is running a different or unidentified WayExpand build; restart IBus or reinstall the matching WayExpand package".into(),
        );
    }

    let mut required = vec![
        "tools",
        "component",
        "manifest",
        "manifest-scope",
        "registered",
        "daemon",
        "selected",
        "engine",
        "config-generation",
        "consent",
    ];
    match report.desktop {
        IbusDesktop::Gnome => {
            required.extend([
                "gnome-session",
                "gnome-source-registered",
                "gnome-source-active",
            ]);
        }
        IbusDesktop::KdeWayland => {
            required.extend([
                "desktop",
                "toolkit-environment",
                "desktop-shell-environment",
            ]);
        }
        IbusDesktop::OtherWayland | IbusDesktop::X11 | IbusDesktop::Unknown => {}
    }
    required.into_iter().find_map(|id| {
        let check = report.check(id);
        if check.is_some_and(|check| check.state == IbusCheckState::Pass) {
            return None;
        }
        Some(match check {
            Some(check) if id == "selected" && check.state != IbusCheckState::Fail => {
                "WayExpand is registered, but another IBus input source is selected. WayExpand left that choice unchanged; select WayExpand in the desktop input-source controls if you want it to receive typing.".into()
            }
            Some(check) if id == "gnome-source-active" => format!(
                "{} — {}. WayExpand did not change the selected GNOME input source.",
                check.title, check.detail
            ),
            Some(check) => format!(
                "IBus engine readiness: {} — {}{}",
                check.title,
                check.detail,
                check
                    .fix
                    .as_deref()
                    .map(|fix| format!("; {fix}"))
                    .unwrap_or_default()
            ),
            None => format!("IBus engine readiness did not report required check `{id}`"),
        })
    })
}

pub(crate) fn terminal_drop_in() -> Option<PathBuf> {
    let config_home = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(
        config_home
            .join("systemd/user/wayexpand-evdev.service.d")
            .join(TERMINAL_DROP_IN),
    )
}

fn evdev_output_drop_in() -> Option<PathBuf> {
    let config_home = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(
        config_home
            .join("systemd/user/wayexpand-evdev.service.d")
            .join(EVDEV_OUTPUT_DROP_IN),
    )
}

#[cfg(test)]
fn terminal_scope_drop_in_enabled(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|contents| {
        contents
            .lines()
            .any(|line| line.trim() == "Environment=WAYEXPAND_TERMINAL_APPS_ONLY=1")
    })
}

fn render_evdev_output_drop_in(output_backend: Option<&str>) -> String {
    format!(
        "# Written by WayExpand setup; per-service output selection.\n[Service]\nEnvironment=WAYEXPAND_BACKEND={}\n",
        output_backend.unwrap_or("")
    )
}

fn plasma_ibus_environment_path() -> Option<PathBuf> {
    let xdg_config_home = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let home = env::var_os("HOME").map(PathBuf::from);
    plasma_ibus_environment_path_from(xdg_config_home.as_deref(), home.as_deref())
}

fn plasma_ibus_environment_path_from(
    xdg_config_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let config_home = match xdg_config_home {
        Some(path) if path.is_absolute() => path.to_path_buf(),
        Some(_) => return None,
        None => home?.join(".config"),
    };
    config_home
        .is_absolute()
        .then(|| config_home.join("plasma-workspace/env/wayexpand-ibus.sh"))
}

fn is_legacy_plasma_ibus_environment(bytes: &[u8]) -> bool {
    let Ok(contents) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut lines = contents.lines();
    if lines
        .next()
        .is_none_or(|line| line.trim() != LEGACY_PLASMA_IBUS_ENVIRONMENT_HEADER)
    {
        return false;
    }
    let mut gtk = false;
    let mut qt = false;
    let mut xim = false;
    for line in lines.map(str::trim).filter(|line| !line.is_empty()) {
        match line {
            line if line.starts_with('#') => {}
            "export GTK_IM_MODULE=ibus" if !gtk => gtk = true,
            "export QT_IM_MODULE=ibus" if !qt => qt = true,
            "export XMODIFIERS=@im=ibus" if !xim => xim = true,
            _ => return false,
        }
    }
    gtk && qt && xim
}

#[derive(Debug)]
struct ConfigMutationJournal {
    path: PathBuf,
    original_revision: wayexpand_core::ConfigRevision,
    original_mode: wayexpand_core::CompatibilityMode,
    original_terminal_apps: Vec<String>,
    original_raw_capture_apps: Vec<String>,
    original_raw_capture_fallback_enabled: bool,
    original_terminal_paste: wayexpand_core::TerminalPaste,
    last_written_revision: Option<wayexpand_core::ConfigRevision>,
    write_attempted: bool,
    replacement_authorization_granted: bool,
}

impl ConfigMutationJournal {
    fn capture() -> Result<Self> {
        Self::capture_at(default_config_path())
    }

    fn capture_at(path: PathBuf) -> Result<Self> {
        let loaded =
            Config::load_versioned(&path).map_err(|error| config_load_error(&path, error))?;
        Ok(Self {
            path,
            original_revision: loaded.revision,
            original_mode: loaded.config.settings.compatibility_mode,
            original_terminal_apps: loaded.config.settings.terminal_apps,
            original_raw_capture_apps: loaded.config.settings.raw_capture_apps,
            original_raw_capture_fallback_enabled: loaded
                .config
                .settings
                .raw_capture_fallback_enabled,
            original_terminal_paste: loaded.config.settings.terminal_paste,
            last_written_revision: None,
            write_attempted: false,
            replacement_authorization_granted: false,
        })
    }

    /// Refuse to edit a configuration that changed since this setup last
    /// read or wrote it. Rollback restores the whole original source, so an
    /// edit that folded in the user's own intervening change (saved while
    /// components were installing, say) would be undone with it; refusing
    /// keeps the user's change, and rollback then leaves the file alone.
    fn ensure_no_intervening_edit(&self, loaded: &wayexpand_core::ConfigRevision) -> Result<()> {
        let expected = self
            .last_written_revision
            .as_ref()
            .unwrap_or(&self.original_revision);
        if loaded != expected {
            bail!(
                "the configuration changed during setup (another program or editor saved it); nothing was overwritten. Rerun setup once the edit is finished"
            );
        }
        Ok(())
    }

    fn note_write(&mut self, revision: wayexpand_core::ConfigRevision) {
        self.last_written_revision = Some(revision);
    }

    fn rollback(&self) -> Result<Vec<String>> {
        if !self.write_attempted {
            return Ok(Vec::new());
        }
        let loaded = Config::load_versioned(&self.path)
            .map_err(|error| config_load_error(&self.path, error))?;
        if loaded.revision == self.original_revision {
            return Ok(Vec::new());
        }
        let mode_changed = loaded.config.settings.compatibility_mode != self.original_mode;
        let terminals_changed = loaded.config.settings.terminal_apps != self.original_terminal_apps;
        let raw_apps_changed =
            loaded.config.settings.raw_capture_apps != self.original_raw_capture_apps;
        let raw_capture_changed = loaded.config.settings.raw_capture_fallback_enabled
            != self.original_raw_capture_fallback_enabled;
        let paste_changed = loaded.config.settings.terminal_paste != self.original_terminal_paste;
        if self
            .last_written_revision
            .as_ref()
            .is_none_or(|expected_revision| loaded.revision != *expected_revision)
        {
            let reason = if self.last_written_revision.is_some() {
                "configuration changed after setup"
            } else {
                "the config write outcome could not be bound to a safe revision"
            };
            let mut remaining = Vec::new();
            if mode_changed {
                remaining.push(format!(
                    "compatibility_mode remains {} because {reason}",
                    loaded.config.settings.compatibility_mode.as_str()
                ));
            }
            if terminals_changed {
                remaining.push(format!(
                    "settings.terminal_apps remains changed because {reason}"
                ));
            }
            if raw_capture_changed {
                remaining.push(format!(
                    "settings.raw_capture_fallback_enabled remains changed because {reason}"
                ));
            }
            if raw_apps_changed {
                remaining.push(format!(
                    "settings.raw_capture_apps remains changed because {reason}"
                ));
            }
            if paste_changed {
                remaining.push(format!(
                    "settings.terminal_paste remains changed because {reason}"
                ));
            }
            if remaining.is_empty() {
                remaining.push(format!("configuration was not restored because {reason}"));
            }
            bail!("{}", remaining.join("; "));
        }
        Config::apply_mutation_if_revision_matches(
            &self.path,
            &loaded.revision,
            wayexpand_core::ConfigMutation::RestoreSource {
                source: self.original_revision.clone(),
            },
        )
        .map_err(|error| {
            config_error(format!(
                "could not restore setup configuration changes: {}",
                error.safe_summary()
            ))
        })?;
        let mut restored = Vec::new();
        if mode_changed {
            restored.push(if self.replacement_authorization_granted {
                "explicit replacement authorization was rolled back with the failed setup".into()
            } else {
                "compatibility_mode was restored".into()
            });
        }
        if terminals_changed {
            restored.push("settings.terminal_apps was restored".into());
        }
        if raw_capture_changed {
            restored.push("settings.raw_capture_fallback_enabled was restored".into());
        }
        if raw_apps_changed {
            restored.push("settings.raw_capture_apps was restored".into());
        }
        if paste_changed {
            restored.push("settings.terminal_paste was restored".into());
        }
        if restored.is_empty() {
            restored.push("the original configuration source snapshot was restored".into());
        }
        Ok(restored)
    }
}

/// Make sure `settings.terminal_apps` lists terminals; returns the list.
fn ensure_terminal_apps(journal: &mut ConfigMutationJournal) -> Result<(Vec<String>, bool)> {
    let path = default_config_path();
    let loaded = Config::load_versioned(&path).map_err(|error| config_load_error(&path, error))?;
    let mut config = loaded.config.clone();
    let changed = enable_terminal_evdev_handoff(&mut config);
    if !changed {
        return Ok((config.settings.terminal_apps, false));
    }
    let paste_enabled = config.settings.terminal_paste != loaded.config.settings.terminal_paste;
    config.validate().map_err(|error| {
        config_error(format!(
            "configuration invalid after edit: {}",
            error.safe_summary()
        ))
    })?;
    journal.ensure_no_intervening_edit(&loaded.revision)?;
    journal.write_attempted = true;
    let revision = Config::apply_mutation_if_revision_matches(
        &path,
        &loaded.revision,
        wayexpand_core::ConfigMutation::ReplaceConfig(config.clone()),
    )
    .map_err(|error| {
        config_error(format!(
            "could not save configuration: {}",
            error.safe_summary()
        ))
    })?;
    journal.note_write(revision);
    step(&format!(
        "Configured app-scoped evdev ownership for {} terminal app IDs",
        config.settings.terminal_apps.len()
    ));
    if paste_enabled {
        step(CLIPBOARD_PASTE_STEP);
    }
    Ok((config.settings.terminal_apps, true))
}

fn enable_terminal_evdev_handoff(config: &mut Config) -> bool {
    let mut changed = false;
    if config.settings.terminal_apps.is_empty() {
        config.settings.terminal_apps = DEFAULT_TERMINAL_APPS
            .iter()
            .map(|app| (*app).to_owned())
            .collect();
        changed = true;
    }
    // The IBus process and the evdev companion are separate input owners.
    // Publish the handoff in the shared config so IBus yields in these apps
    // even when a terminal advertises surrounding-text support.
    if !config.settings.raw_capture_fallback_enabled {
        config.settings.raw_capture_fallback_enabled = true;
        enable_default_clipboard_paste(config);
        changed = true;
    }
    changed
}

/// On the first evdev handoff, turn on clipboard paste so multi-line
/// snippets work in terminals and browsers get one atomic Ctrl+V instead of
/// synthetic typing. Only called when the handoff is newly enabled, so a
/// later explicit `terminal_paste = "off"` survives re-running setup.
fn enable_default_clipboard_paste(config: &mut Config) -> bool {
    if config.settings.terminal_paste != wayexpand_core::TerminalPaste::Off {
        return false;
    }
    config.settings.terminal_paste = wayexpand_core::TerminalPaste::Multiline;
    true
}

const CLIPBOARD_PASTE_STEP: &str = "Enabled clipboard paste for terminals and browsers (terminal_paste = \"multiline\"); choose \"Off: type\" under terminal paste in Settings to type instead";

/// IBus replacement is verified but not atomic, which the default
/// `compatibility_mode = "off"` refuses. Ask for that consent explicitly;
/// `--yes` never grants it on the user's behalf.
fn replacement_authorization_required(mode: wayexpand_core::CompatibilityMode) -> bool {
    mode == wayexpand_core::CompatibilityMode::Off
}

fn ensure_replacement_consent(
    options: IbusSetupOptions,
    journal: &mut ConfigMutationJournal,
) -> Result<bool> {
    let path = default_config_path();
    let loaded = Config::load_versioned(&path).map_err(|error| config_load_error(&path, error))?;
    if !replacement_authorization_required(loaded.config.settings.compatibility_mode) {
        return Ok(false);
    }
    for line in IBUS_NON_ATOMIC_CONSENT_DETAILS {
        println!("  {line}");
    }
    if !options.accept_non_atomic_replacement && options.assume_yes {
        println!("  Not changed by --yes. Enable it with compatibility_mode = \"tracked-focus\" under [settings] in {}", path.display());
        return Ok(true);
    }
    if !options.accept_non_atomic_replacement && !prompt_yes_no(
        "  Allow non-atomic replacement after checking the trigger text (compatibility_mode = \"tracked-focus\")? [Y/n] ",
        true,
    )? {
        println!(
            "  Left compatibility_mode off; IBus will recognize triggers but not replace them."
        );
        return Ok(true);
    }
    let mut config = loaded.config.clone();
    config.settings.compatibility_mode = wayexpand_core::CompatibilityMode::TrackedFocus;
    config.validate().map_err(|error| {
        config_error(format!(
            "configuration invalid after edit: {}",
            error.safe_summary()
        ))
    })?;
    journal.ensure_no_intervening_edit(&loaded.revision)?;
    journal.write_attempted = true;
    let revision = Config::apply_mutation_if_revision_matches(
        &path,
        &loaded.revision,
        wayexpand_core::ConfigMutation::ReplaceConfig(config.clone()),
    )
    .map_err(|error| {
        config_error(format!(
            "could not save configuration: {}",
            error.safe_summary()
        ))
    })?;
    journal.note_write(revision);
    journal.replacement_authorization_granted = true;
    step("Set compatibility_mode = \"tracked-focus\"");
    Ok(false)
}

fn persist_gnome_setup_resume(
    session_restart_required: bool,
    config_path: &Path,
    options: IbusSetupOptions,
) -> std::result::Result<(), wayexpand_core::SetupResumeError> {
    if !session_restart_required {
        return Ok(());
    }
    // Record the plan approved for this pause, so a continuation finishes
    // without the review only while nothing about it has changed. A build
    // without a known commit records none, so the review is always shown.
    let build = wayexpand_core::setup_build_identity(
        env!("WAYEXPAND_BUILD_VERSION"),
        env!("WAYEXPAND_COMMIT"),
    );
    let plan = build
        .zip(Config::load_versioned(config_path).ok())
        .map(|(build, loaded)| {
            wayexpand_core::gnome_setup_plan(
                loaded.config.settings.compatibility_mode,
                options.terminals,
                options.evdev_apps,
                &build,
            )
        });
    wayexpand_core::mark_gnome_ibus_setup_resume_detailed(config_path, plan.as_deref())
}

/// Reopen WayExpand once after the logout so the user does not have to
/// remember to come back. Setup is already paused safely without it. Only
/// the first pause of a continuation reopens automatically.
fn install_finish_setup_reopen(already_resuming: bool, config_path: &Path) {
    if already_resuming {
        println!("Setup paused again after a login. After you log back in, open WayExpand and choose Finish setup, or run `wayexpand doctor --gnome` to see why GNOME has not loaded the extension.");
        return;
    }
    match crate::setup_service::desktop_gui_executable() {
        Some(gui) => match wayexpand_core::install_finish_setup_autostart(&gui, config_path) {
            Ok(_) => println!("WayExpand will reopen after you log back in to finish setup."),
            Err(error) => println!(
                "After you log back in, open WayExpand to finish setup (could not add the one-time login entry: {error})."
            ),
        },
        None => println!("After you log back in, run `wayexpand setup` to finish."),
    }
}

fn gnome_extension_retention_note() -> &'static str {
    if IbusDesktop::detect() == IbusDesktop::Gnome {
        " The GNOME extension may remain installed or enabled; run `wayexpand doctor --gnome` to inspect it."
    } else {
        ""
    }
}

/// Runtime state changed during activation. Persistent files and user config
/// are tracked separately by `SetupTransaction`.
#[derive(Debug, Default)]
struct SessionSnapshot {
    /// Whether an IBus daemon existed before setup; a newly-started desktop
    /// daemon may remain after failure and must be reported if not stoppable.
    ibus_daemon_was_running: bool,
    /// `ibus engine` before setup, if IBus was running.
    global_engine: Option<String>,
    /// Raw `gsettings get` value of IBus' input-method list.
    preload_engines: Option<String>,
    /// Value installed by this setup, when it changed the list.
    preload_engines_after: Option<String>,
    /// KWin's previous `[Wayland] InputMethod`, recorded when setup changed it.
    kwin_input_method: Option<Option<String>>,
    /// GNOME's typed input-source list and active source, when applicable.
    gnome_input_sources: Option<crate::gnome_input_sources::Snapshot>,
    /// State before any component installation/restart, used if failure occurs
    /// before the later activation-time GNOME snapshot can be captured.
    gnome_input_sources_original: Option<crate::gnome_input_sources::Snapshot>,
    /// Original service state for every route that setup may affect.
    services: Vec<OriginalServiceState>,
}

#[derive(Debug, Default)]
struct TransactionRollback {
    restored: Vec<String>,
    remaining: Vec<String>,
}

#[derive(Debug)]
struct SetupTransaction {
    component: ComponentInstallJournal,
    shared_engine: ComponentInstallJournal,
    config: ConfigMutationJournal,
    prepared_file: Option<PreparedFileJournal>,
    legacy_plasma_environment: Option<LegacyPlasmaEnvironmentJournal>,
    gnome_input_sources_original: Option<crate::gnome_input_sources::Snapshot>,
    session: Option<SessionSnapshot>,
    gnome_extension: Option<crate::gnome_extension::GnomeExtensionTransaction>,
    ibus_generation_before: Option<IbusGenerationMarker>,
    evdev_handoff_config_changed: bool,
}

#[derive(Debug, Clone, Copy)]
struct IbusGenerationMarker {
    pid: u32,
    generation: u64,
}

#[derive(Debug, Clone, Copy)]
struct IbusHandoffObservation {
    pid: u32,
    live: bool,
    diagnostics_available: bool,
    generation: u64,
    requested_generation: u64,
    mismatches: u64,
    reload_failed: bool,
}

fn current_ibus_generation_marker() -> Option<IbusGenerationMarker> {
    let reading = wayexpand_backend_ibus::telemetry::read_status()?;
    reading.live.then_some(IbusGenerationMarker {
        pid: reading.status.pid,
        generation: reading.status.config_generation,
    })
}

fn ibus_handoff_generation_is_ready(
    before: Option<IbusGenerationMarker>,
    require_advance: bool,
    observed: IbusHandoffObservation,
) -> bool {
    let advanced = !require_advance
        || before.is_none_or(|before| {
            observed.pid != before.pid || observed.generation > before.generation
        });
    observed.live
        && advanced
        && observed.diagnostics_available
        && observed.generation == observed.requested_generation
        && observed.mismatches == 0
        && !observed.reload_failed
}

/// Wait until the active IBus process has published the configuration that
/// assigns matching ownership to the evdev companion. The IBus status
/// publisher only marks a generation current after all live input contexts
/// have adopted it, so starting evdev before this acknowledgment could create
/// two simultaneous matchers in a terminal or browser.
fn wait_for_ibus_evdev_handoff(
    before: Option<IbusGenerationMarker>,
    require_advance: bool,
) -> Result<()> {
    let deadline = Instant::now() + IBUS_HANDOFF_TIMEOUT;
    loop {
        if let Some(reading) = wayexpand_backend_ibus::telemetry::read_status() {
            let status = reading.status;
            if ibus_handoff_generation_is_ready(
                before,
                require_advance,
                IbusHandoffObservation {
                    pid: status.pid,
                    live: reading.live,
                    diagnostics_available: status.config_generation_diagnostics_available,
                    generation: status.config_generation,
                    requested_generation: status.config_generation_requested,
                    mismatches: status.config_generation_mismatches,
                    reload_failed: status.config_reload_error.is_some(),
                },
            ) {
                step("IBus acknowledged the evdev app-ownership configuration");
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            bail!("WX-IBUS-HANDOFF-001: IBus did not acknowledge the evdev ownership configuration within {} seconds; the evdev companion was not started. Check `wayexpand ibus status --json`, then retry setup.", IBUS_HANDOFF_TIMEOUT.as_secs());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

impl SetupTransaction {
    fn capture() -> Result<Self> {
        let prepared_file = Some(PreparedFileJournal::capture(
            terminal_drop_in().context("cannot locate the systemd user directory")?,
        )?);
        Ok(Self {
            // Persistent file snapshots are taken before file changes. The
            // live GNOME source is captured later, once the Shell bridge is
            // verified and immediately before input-source activation.
            component: ComponentInstallJournal::capture()?,
            shared_engine: ComponentInstallJournal::capture_limited(
                shared_engine_path(),
                MAX_SHARED_ENGINE_BYTES,
            )?,
            config: ConfigMutationJournal::capture()?,
            prepared_file,
            legacy_plasma_environment: LegacyPlasmaEnvironmentJournal::capture()?,
            // GNOME's live source snapshot requires the Shell bridge. Capture
            // it later, after extension preflight has proved that bridge is
            // loaded, but before setup activates or changes the source.
            gnome_input_sources_original: None,
            session: None,
            gnome_extension: None,
            ibus_generation_before: current_ibus_generation_marker(),
            evdev_handoff_config_changed: false,
        })
    }

    fn commit(&mut self) -> Result<()> {
        if let Some(extension) = self.gnome_extension.as_mut() {
            if let Err(error) = extension.commit() {
                let rollback = self.rollback();
                let summary = transaction_rollback_summary(rollback);
                bail!("could not commit the GNOME extension install journal: {error}. Setup changes were rolled back where possible.\n{summary}");
            }
        }
        Ok(())
    }

    fn rollback(&mut self) -> TransactionRollback {
        let mut report = TransactionRollback::default();
        if let Some(legacy) = self.legacy_plasma_environment.as_mut() {
            match legacy.rollback() {
                Ok(restored) => report.restored.extend(restored),
                Err(error) => report
                    .remaining
                    .push(format!("legacy Plasma IBus environment rollback: {error}")),
            }
        }
        // WX-1229B-01: deactivate the IBus route first, then restore the
        // settings and drop-in that gave it terminals, and only then restart
        // a capture service that setup stopped.
        let route_failures = self
            .session
            .as_ref()
            .map(SessionSnapshot::rollback_route)
            .unwrap_or_default();
        let route_restored = route_failures.is_empty();
        report.remaining.extend(route_failures);
        // Restoring "WayExpand" as the previous engine leaves IBus live.
        // Without its terminal-scope drop-in, a restarted evdev service
        // would capture in every application.
        let mut drop_in_restored = true;
        if let Some(prepared_file) = &self.prepared_file {
            match prepared_file.restore() {
                Ok(true) => report.restored.push(format!(
                    "prepared service drop-in {} restored",
                    prepared_file.target.display()
                )),
                Ok(false) => {}
                Err(error) => {
                    drop_in_restored = false;
                    report.remaining.push(format!(
                        "prepared service drop-in {}: {error}",
                        prepared_file.target.display()
                    ));
                }
            }
        }
        let config_restored = match self.config.rollback() {
            Ok(restored) => {
                report.restored.extend(restored);
                true
            }
            Err(error) => {
                report.remaining.push(error.to_string());
                false
            }
        };
        let ibus_still_selected = self
            .session
            .as_ref()
            .is_some_and(|session| session.global_engine.as_deref() == Some("wayexpand"));
        let route_deactivated = capture_may_restart(
            route_restored,
            ibus_still_selected,
            config_restored && drop_in_restored,
        );
        if let Some(session) = &self.session {
            let failures = session.restore_services(route_deactivated);
            if failures.is_empty() && route_deactivated {
                report.restored.push(
                    "active input source, IBus preload list, KWin route, and service states".into(),
                );
            } else {
                report.remaining.extend(failures);
            }
        }
        match self.component.restore() {
            Ok(true) if self.component.original.is_some() => {
                report.restored.push(format!(
                    "original IBus component restored (SHA-256 {})",
                    self.component
                        .original
                        .as_ref()
                        .map(|state| state.sha256.as_str())
                        .unwrap_or("unknown")
                ));
            }
            Ok(true) => report.restored.push("new IBus component removed".into()),
            Ok(false) => {}
            Err(error) => report.remaining.push(format!(
                "IBus component {}: {error}",
                self.component.target.display()
            )),
        }
        match self.shared_engine.restore() {
            Ok(true) if self.shared_engine.original.is_some() => report
                .restored
                .push("original shared IBus engine restored".into()),
            Ok(true) => report
                .restored
                .push("new shared IBus engine removed".into()),
            Ok(false) => {}
            Err(error) => report.remaining.push(format!(
                "shared IBus engine {}: {error}",
                self.shared_engine.target.display()
            )),
        }
        if let Some(extension) = self.gnome_extension.as_mut() {
            match extension.rollback() {
                Ok(()) => report.restored.push(
                    "GNOME Shell extension directory and enablement settings restored".into(),
                ),
                Err(error) => report
                    .remaining
                    .push(format!("GNOME Shell extension rollback: {error}")),
            }
        }
        report
    }

    fn retained_prepared_changes(&self) -> Vec<String> {
        let mut changes = Vec::new();
        if self.session.as_ref().is_some_and(|session| {
            !session.ibus_daemon_was_running && IbusDaemonProcess::find().is_some()
        }) {
            changes.push(
                "the desktop IBus daemon is now running and remains under desktop-session control"
                    .into(),
            );
        }
        if self.component.install_attempted && self.component.installed != self.component.original {
            let state = self
                .component
                .installed
                .as_ref()
                .map(|state| format!("SHA-256 {}", state.sha256))
                .unwrap_or_else(|| "state could not be verified".into());
            changes.push(format!(
                "IBus component at {} was {} by setup ({state})",
                self.component.target.display(),
                if self.component.original.is_some() {
                    "replaced"
                } else {
                    "installed"
                },
            ));
        }
        if self.config.last_written_revision.is_some() {
            changes.push(
                "WayExpand setup configuration changes are retained (inspect compatibility_mode and settings.terminal_apps)".into(),
            );
        }
        if let Some(file) = &self.prepared_file {
            if file.attempted && file.written != file.original {
                changes.push(format!(
                    "prepared service drop-in at {} is retained",
                    file.target.display()
                ));
            }
        }
        changes
    }
}

fn transaction_rollback_summary(report: TransactionRollback) -> String {
    if report.remaining.is_empty() {
        if report.restored.is_empty() {
            "No persistent setup changes needed rollback.".into()
        } else {
            format!("Setup rollback restored: {}.", report.restored.join("; "))
        }
    } else {
        let restored = if report.restored.is_empty() {
            "No changes were confirmed restored.".to_owned()
        } else {
            format!("Restored: {}.", report.restored.join("; "))
        };
        format!(
            "Setup rollback was incomplete. {restored} Changes remaining or requiring review: {}.",
            report.remaining.join("; ")
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OriginalServiceState {
    service: UserService,
    installed: bool,
    enabled: bool,
    unit_file_state: String,
    active: bool,
}

impl OriginalServiceState {
    fn capture(service: UserService, state: UnitState) -> Self {
        Self {
            service,
            installed: state.installed,
            enabled: state.enabled,
            unit_file_state: if state.unit_file_state.is_empty() {
                if state.enabled {
                    "enabled".into()
                } else {
                    "disabled".into()
                }
            } else {
                state.unit_file_state
            },
            active: state.active,
        }
    }
}

impl SessionSnapshot {
    fn capture(
        inventory: &ServiceInventory,
        original_gnome_input_sources: Option<crate::gnome_input_sources::Snapshot>,
    ) -> Result<Self> {
        let ibus_daemon_running = IbusDaemonProcess::find().is_some();
        let global_engine = ibus_daemon_running
            .then(|| command_output_with_status("ibus", &["engine"]))
            .flatten()
            .map(|(_, engine)| engine)
            .map(|engine| engine.trim().to_owned())
            .filter(|engine| !engine.is_empty());
        if ibus_daemon_running && global_engine.is_none() {
            bail!("could not capture the active IBus input source; refusing to change the session without a rollback value");
        }
        Ok(Self {
            ibus_daemon_was_running: ibus_daemon_running,
            global_engine,
            preload_engines: command_output(
                "gsettings",
                &["get", "org.freedesktop.ibus.general", "preload-engines"],
            )
            .map(|value| value.trim().to_owned()),
            // Captured immediately before GNOME source activation, after any
            // potentially slow IBus registry refresh.
            gnome_input_sources: None,
            gnome_input_sources_original: original_gnome_input_sources,
            services: UserService::ALL
                .into_iter()
                .map(|service| OriginalServiceState::capture(service, inventory.state(service)))
                .collect(),
            ..Self::default()
        })
    }

    // Runtime session changes are undone in ownership order: the IBus route
    // first (`rollback_route`), services last (`restore_services`). The
    // enclosing `SetupTransaction` restores configuration between the two.

    /// Restore the input method that was selected before setup, so the IBus
    /// route no longer receives keys. Returns what could not be restored.
    fn rollback_route(&self) -> Vec<String> {
        self.rollback_route_with(
            kwriteconfig(),
            &mut run_rollback_command,
            &mut read_rollback_command,
        )
    }

    /// Restore the WayExpand services to their state before setup, then
    /// check them. A capture service is restarted only when the IBus route
    /// was deactivated (`route_deactivated`): otherwise both would own the
    /// same fields (WX-1229B-01), so it is left stopped and reported.
    fn restore_services(&self, route_deactivated: bool) -> Vec<String> {
        let mut failures = self.restore_services_with(route_deactivated, &mut run_rollback_command);
        let restored = ServiceInventory::probe();
        for original in &self.services {
            if !original.installed || self.held_back(original, route_deactivated) {
                continue;
            }
            let actual = restored.state(original.service);
            if actual.installed != original.installed
                || actual.enabled != original.enabled
                || actual.unit_file_state != original.unit_file_state
                || actual.active != original.active
            {
                failures.push(format!(
                    "{} expected installed={}, enablement={}, enabled={}, active={} but found installed={}, enablement={}, enabled={}, active={}",
                    original.service.unit(),
                    original.installed,
                    original.unit_file_state,
                    original.enabled,
                    original.active,
                    actual.installed,
                    actual.unit_file_state,
                    actual.enabled,
                    actual.active
                ));
            }
        }
        if !self.ibus_daemon_was_running && IbusDaemonProcess::find().is_some() {
            failures.push(
                "IBus daemon was not running before setup and remains running after rollback"
                    .into(),
            );
        }
        if !failures.is_empty() {
            eprintln!(
                "Setup rollback could not restore every service state: {}",
                failures.join(", ")
            );
        }
        failures
    }

    /// A capture service that was running is not restarted while the IBus
    /// route may still be live (`route_deactivated` false, see
    /// [`capture_may_restart`]).
    fn held_back(&self, original: &OriginalServiceState, route_deactivated: bool) -> bool {
        !route_deactivated
            && (original.active || original.enabled)
            && matches!(
                original.service,
                UserService::Evdev | UserService::InputMethod
            )
    }

    /// Route first, then services, with no configuration step between
    /// (the GNOME source repair, which changes no configuration).
    fn rollback_with(
        &self,
        kwriteconfig_program: Option<&str>,
        mut run: impl FnMut(&str, &[&str]) -> bool,
        mut read: impl FnMut(&str, &[&str]) -> Option<String>,
    ) -> Vec<String> {
        let mut failures = self.rollback_route_with(kwriteconfig_program, &mut run, &mut read);
        let route_deactivated = failures.is_empty();
        failures.extend(self.restore_services_with(route_deactivated, &mut run));
        failures
    }

    fn rollback_route_with(
        &self,
        kwriteconfig_program: Option<&str>,
        run: &mut impl FnMut(&str, &[&str]) -> bool,
        read: &mut impl FnMut(&str, &[&str]) -> Option<String>,
    ) -> Vec<String> {
        println!("Setup did not complete; restoring your previous input-method setup…");
        let mut failures = Vec::new();
        if let (Some(previous), Some(kwriteconfig)) =
            (&self.kwin_input_method, kwriteconfig_program)
        {
            let mut arguments = KWIN_INPUT_METHOD_KEY.to_vec();
            match previous {
                Some(value) => arguments.push(value),
                None => arguments.push("--delete"),
            }
            if !run(kwriteconfig, &arguments) {
                failures.push("KWin input method".into());
            }
        }
        if let (Some(expected), Some(original)) =
            (&self.preload_engines_after, &self.preload_engines)
        {
            let current = read(
                "gsettings",
                &["get", "org.freedesktop.ibus.general", "preload-engines"],
            )
            .map(|value| value.trim().to_owned());
            if current.as_deref() == Some(expected.as_str()) {
                if !run(
                    "gsettings",
                    &[
                        "set",
                        "org.freedesktop.ibus.general",
                        "preload-engines",
                        original,
                    ],
                ) {
                    failures.push("IBus preloaded engines could not be restored".into());
                }
            } else if current.as_deref() != Some(original.as_str()) {
                failures.push(
                    "IBus preload list changed after setup; leaving the newer value untouched"
                        .into(),
                );
            }
        }
        if let Some(gnome) = self
            .gnome_input_sources
            .as_ref()
            .or(self.gnome_input_sources_original.as_ref())
        {
            if let Err(error) = gnome.restore_with(
                crate::gnome_input_sources::sources_raw,
                |key, value| {
                    run(
                        "gsettings",
                        &["set", "org.gnome.desktop.input-sources", key, value],
                    )
                },
                || crate::gnome_input_sources::active_source().ok(),
                crate::gnome_input_sources::rollback_activate,
            ) {
                failures.push(format!("GNOME input sources ({error})"));
            }
        }
        if let Some(engine) = self
            .global_engine
            .as_deref()
            .filter(|engine| *engine != "wayexpand")
        {
            let requested = run("ibus", &["engine", engine]);
            let selected = read("ibus", &["engine"]).map(|value| value.trim().to_owned());
            if selected
                .as_deref()
                .is_some_and(|selected| selected != engine)
                || (!requested && selected.as_deref() != Some(engine))
            {
                failures.push("IBus selected engine".into());
            }
        }
        failures
    }

    fn restore_services_with(
        &self,
        route_deactivated: bool,
        run: &mut impl FnMut(&str, &[&str]) -> bool,
    ) -> Vec<String> {
        let mut failures = Vec::new();
        for original in &self.services {
            if !original.installed {
                continue;
            }
            let unit = original.service.unit();
            if self.held_back(original, route_deactivated) {
                failures.push(format!(
                    "{unit} was left stopped: the IBus route is still live (it could not be deactivated, or WayExpand was already the selected engine and the settings could not be restored), and starting it again would give the same fields two expansion owners"
                ));
                continue;
            }
            if let Some(commands) =
                crate::setup_transaction::enablement_commands(unit, &original.unit_file_state)
            {
                for arguments in commands {
                    let arguments = arguments.iter().map(String::as_str).collect::<Vec<_>>();
                    if !run("systemctl", &arguments) {
                        failures.push(format!("{unit} enablement={}", original.unit_file_state));
                    }
                }
            }
            let active_action = if original.active { "start" } else { "stop" };
            if !run("systemctl", &["--user", active_action, unit]) {
                failures.push(format!("{unit} active={}", original.active));
            }
        }
        failures
    }
}

fn run_rollback_command(program: &str, arguments: &[&str]) -> bool {
    run_setup_command(program, arguments).is_ok_and(|status| status.success())
}

fn read_rollback_command(program: &str, arguments: &[&str]) -> Option<String> {
    if program == "ibus" && arguments == ["engine"] {
        command_output_with_status(program, arguments).map(|(_, output)| output)
    } else {
        command_output(program, arguments)
    }
}

/// Return a loaded systemd user unit only when it demonstrably owns the
/// running IBus daemon. IBus unit names differ between distributions, so
/// discovery is based on the manager's live unit list and MainPID.
fn systemd_unit_for_ibus(pid: u32) -> Option<String> {
    let units = command_output(
        "systemctl",
        &[
            "--user",
            "list-units",
            "--type=service",
            "--all",
            "--no-legend",
            "--no-pager",
        ],
    )?;
    units.lines().find_map(|line| {
        let unit = line.split_whitespace().next()?;
        let lower = unit.to_ascii_lowercase();
        if !unit.ends_with(".service")
            || !(lower.starts_with("ibus") || lower.starts_with("org.freedesktop.ibus"))
        {
            return None;
        }
        let main_pid = command_output(
            "systemctl",
            &["--user", "show", unit, "--property=MainPID", "--value"],
        )?;
        (main_pid.trim().parse::<u32>().ok() == Some(pid)).then(|| unit.to_owned())
    })
}

fn gnome_session_connection_state(report: &chain::IbusChainReport) -> &'static str {
    let session = report.check("gnome-session").map(|check| check.state);
    let daemon = report.check("daemon").map(|check| check.state);
    match (session, daemon) {
        (Some(IbusCheckState::Pass), Some(IbusCheckState::Pass)) => "PASS",
        (Some(IbusCheckState::Fail), _) | (_, Some(IbusCheckState::Fail)) => "FAIL",
        _ => "UNKNOWN",
    }
}

fn gnome_activation_failures(report: &chain::IbusChainReport) -> Vec<String> {
    [
        "gnome-session",
        "gnome-source-registered",
        "gnome-source-active",
        "daemon",
        "registered",
        "selected",
    ]
    .iter()
    .filter_map(|id| report.check(id))
    .filter(|check| check.state != IbusCheckState::Pass)
    .map(|check| format!("{}: {}", check.title, check.detail))
    .collect()
}

fn gnome_selects_ibus_engine_through_shell(desktop: IbusDesktop) -> bool {
    desktop == IbusDesktop::Gnome
}

fn ibus_selection_ready(shell_managed: bool, selected: bool, engine_live: bool) -> bool {
    selected && (!shell_managed || engine_live)
}

fn ensure_ibus_engine_selected(shell_managed: bool) -> Result<()> {
    let shell_activation_window = if shell_managed {
        Duration::from_secs(2)
    } else {
        Duration::ZERO
    };
    let ready = || {
        ibus_selection_ready(
            shell_managed,
            wayexpand_backend_ibus::global_engine_selected(),
            wayexpand_backend_ibus::telemetry::read_status().is_some_and(|reading| reading.live),
        )
    };
    if wait_until(shell_activation_window, ready) {
        return Ok(());
    }

    // Shell's source activation can complete its UI update before IBus changes
    // engines. Give that asynchronous request time to finish before applying a
    // bounded fallback; issuing both requests concurrently cancels activation.
    let _ = run_setup_command("ibus", &["engine", "wayexpand"]);
    if wait_until(Duration::from_secs(5), ready) {
        Ok(())
    } else {
        bail!("could not select the WayExpand IBus engine; check that `ibus list-engine --name-only` lists `wayexpand`")
    }
}

fn restart_failure(desktop: IbusDesktop, reason: &str) -> anyhow::Error {
    if desktop != IbusDesktop::Gnome {
        return anyhow::anyhow!("could not refresh the IBus component registry: {reason}");
    }
    let report = chain::diagnose();
    let registration = report
        .check("gnome-source-registered")
        .map(|check| check.state)
        .unwrap_or(IbusCheckState::Unknown);
    let registry = if wayexpand_backend_ibus::engine_available() {
        "PASS"
    } else {
        "FAIL"
    };
    anyhow::anyhow!(
        "WX-GNOME-IBUS-RESTART: {reason}\nGNOME input-source registration: {}\nIBus registry: {}\nDesktop session connection: {}\nSetup will preserve or restore the previous input source.",
        registration.label().to_ascii_uppercase(),
        registry,
        gnome_session_connection_state(&report),
    )
}

/// Refresh the IBus registry only when the installed engine is absent from
/// the live daemon. Prefer a discovered systemd unit only when it owns that
/// exact daemon process; otherwise use IBus's own restart command and check
/// its result. GNOME must reconnect both its Shell and IBus session-bus names.
fn refresh_ibus_component_registry(desktop: IbusDesktop) -> Result<()> {
    if wayexpand_backend_ibus::engine_available() {
        return Ok(());
    }
    let daemon = IbusDaemonProcess::find();
    if desktop == IbusDesktop::Gnome {
        let report = chain::diagnose();
        let session_state = report
            .check("gnome-session")
            .map(|check| check.state)
            .unwrap_or(IbusCheckState::Unknown);
        let daemon_state = report
            .check("daemon")
            .map(|check| check.state)
            .unwrap_or(IbusCheckState::Unknown);
        if session_state != IbusCheckState::Pass
            || (daemon.is_some() && daemon_state != IbusCheckState::Pass)
        {
            return Err(restart_failure(
                desktop,
                "the active GNOME/IBus session could not be confirmed; no restart was attempted",
            ));
        }
    }
    let restart_result = if let Some(pid) = daemon.as_ref().map(|process| process.pid) {
        if let Some(unit) = systemd_unit_for_ibus(pid) {
            step(&format!(
                "Refreshing IBus component registry through {unit}"
            ));
            run_setup_command("systemctl", &["--user", "restart", &unit])
        } else if wayexpand_backend_ibus::restart::restart_method()
            == wayexpand_backend_ibus::restart::IbusRestartMethod::KwinInputMethod
        {
            // KWin owns this IBus; `ibus restart` would hang waiting for a
            // daemon KWin never relaunches.
            step("Refreshing the IBus component registry through KWin's input method (input pauses briefly)");
            wayexpand_backend_ibus::restart::restart_through_kwin(Duration::from_secs(30))
                .map(|_| std::os::unix::process::ExitStatusExt::from_raw(0))
                .map_err(anyhow::Error::msg)
        } else {
            step("Refreshing the IBus component registry (the desktop-managed IBus session may pause briefly)");
            run_setup_command("ibus", &["restart"])
        }
    } else {
        step("Starting the desktop IBus session so it can load the WayExpand component");
        run_setup_command("ibus", &["start"])
    };
    let status = restart_result.map_err(|error| restart_failure(desktop, &error.to_string()))?;
    if !status.success() {
        return Err(restart_failure(
            desktop,
            &format!("IBus start/restart command exited with {status}"),
        ));
    }
    let connected_and_registered = || {
        let Some(_daemon) = IbusDaemonProcess::find() else {
            return false;
        };
        let ibus_owner = command_output(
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
                "org.freedesktop.IBus",
            ],
        )
        .is_some_and(|value| value.trim() == "b true");
        let desktop_connected = if desktop == IbusDesktop::Gnome {
            command_output(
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
                    "org.gnome.Shell",
                ],
            )
            .is_some_and(|value| value.trim() == "b true")
        } else {
            true
        };
        ibus_owner && desktop_connected && wayexpand_backend_ibus::engine_available()
    };
    if !wait_until(Duration::from_secs(20), connected_and_registered) {
        return Err(restart_failure(
            desktop,
            "IBus restarted, but the WayExpand engine or desktop session did not reconnect",
        ));
    }
    step("IBus reconnected and registered the WayExpand engine");
    Ok(())
}

const KWIN_INPUT_METHOD_KEY: [&str; 7] = [
    "--notify",
    "--file",
    "kwinrc",
    "--group",
    "Wayland",
    "--key",
    "InputMethod",
];

fn kwriteconfig() -> Option<&'static str> {
    ["kwriteconfig6", "kwriteconfig5"]
        .into_iter()
        .find(|program| command_output("sh", &["-c", &format!("command -v {program}")]).is_some())
}

/// Which daemon unit runs beside IBus after setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompanionService {
    /// The app-scoped evdev daemon (it also serves the control socket).
    Terminals,
    /// The control-only daemon.
    Control,
    /// No companion unit is installed; IBus still expands.
    None,
}

/// Phase 1: everything setup needs, checked before anything changes.
fn preflight(options: IbusSetupOptions, inventory: &ServiceInventory) -> Result<CompanionService> {
    require_coordinated_ibus_fallback(options.evdev_apps)?;
    if command_output("sh", &["-c", "command -v ibus"]).is_none() {
        bail!(
            "IBus is not installed. {} Rerun `wayexpand setup --backend ibus`.",
            wayexpand_backend_ibus::chain::missing_ibus_package_fix()
        );
    }
    if engine_binary().is_none() {
        bail!("the `wayexpand-ibus` engine is not installed; reinstall WayExpand");
    }
    let path = default_config_path();
    Config::load_versioned(&path).map_err(|error| config_load_error(&path, error))?;
    if IbusDesktop::detect() == IbusDesktop::KdeWayland
        && !kwin_input_method().is_some_and(|value| value.to_ascii_lowercase().contains("ibus"))
    {
        if !Path::new(KWIN_IBUS_INPUT_METHOD).exists() {
            bail!(
                "{KWIN_IBUS_INPUT_METHOD} is missing; install the IBus GTK 3 panel (for example the `ibus-gtk3` package) and rerun setup"
            );
        }
        if kwriteconfig().is_none() {
            bail!("kwriteconfig6 is not installed; set System Settings → Keyboard → Virtual Keyboard → \"IBus Wayland\" yourself, then rerun setup");
        }
    }
    // A prior evdev companion is not kept beside IBus until runtime ownership
    // uses an acknowledged lease. The activation transaction below disables
    // the evdev unit before starting this IBus topology.
    if inventory.installed(UserService::Control) {
        Ok(CompanionService::Control)
    } else {
        println!("  Note: wayexpand-control.service is not installed, so quick insert and hotkeys");
        println!("  will not run beside IBus. Reinstall WayExpand to add it; IBus expansion works without it.");
        Ok(CompanionService::None)
    }
}

/// Phase 2 (part): the terminal list and the drop-in that limits the evdev
/// daemon to it. Inert until the unit is started.
fn prepare_terminals(
    journal: &mut ConfigMutationJournal,
    file_journal: &mut PreparedFileJournal,
) -> Result<bool> {
    let (apps, config_changed) = ensure_terminal_apps(journal)?;
    file_journal.write(terminal_scope_drop_in_contents())?;
    step(&format!(
        "Prepared wayexpand-evdev.service to expand only in terminal_apps ({} app IDs)",
        apps.len()
    ));
    Ok(config_changed)
}

fn terminal_scope_drop_in_contents() -> &'static [u8] {
    b"# Written by `wayexpand setup --backend ibus --terminals`.\n\
      # IBus expands in apps; this evdev daemon expands only in settings.terminal_apps.\n\
      [Service]\nEnvironment=WAYEXPAND_BACKEND=\nEnvironment=WAYEXPAND_TERMINAL_APPS_ONLY=1\n"
}

/// Prepare the explicit evdev-owned application list. The IBus engine uses
/// the same list to yield matcher ownership only when the authenticated
/// compositor tracker identifies one of these applications.
fn prepare_evdev_apps(
    config_journal: &mut ConfigMutationJournal,
    file_journal: &mut PreparedFileJournal,
) -> Result<bool> {
    let path = default_config_path();
    let loaded = Config::load_versioned(&path).map_err(|error| config_load_error(&path, error))?;
    let mut config = loaded.config.clone();
    let (config_changed, defaults_seeded) = apply_evdev_browser_defaults(&mut config);
    if defaults_seeded {
        step("Selected known Firefox, Chromium, Chrome, Brave, Edge, Vivaldi, and Opera app IDs; verify your browser's ID if it is not matched");
    }
    if config_changed {
        config.validate().map_err(|error| {
            config_error(format!(
                "configuration invalid after enabling the scoped evdev fallback: {}",
                error.safe_summary()
            ))
        })?;
        config_journal.ensure_no_intervening_edit(&loaded.revision)?;
        config_journal.write_attempted = true;
        let revision = Config::apply_mutation_if_revision_matches(
            &path,
            &loaded.revision,
            wayexpand_core::ConfigMutation::ReplaceConfig(config.clone()),
        )
        .map_err(|error| {
            config_error(format!(
                "could not enable the scoped evdev fallback: {}",
                error.safe_summary()
            ))
        })?;
        config_journal.note_write(revision);
        if config.settings.terminal_paste != loaded.config.settings.terminal_paste {
            step(CLIPBOARD_PASTE_STEP);
        }
    }
    let raw_capture_app_count = config.settings.raw_capture_apps.len();
    let terminal_app_count = config.settings.terminal_apps.len();
    file_journal.write(
        b"# Written by `wayexpand setup --evdev-apps`.\n\
         # Evdev observes raw keyboard events globally but matches only configured app IDs.\n\
         # Matching is restricted to terminal_apps and enabled raw_capture_apps.\n\
         [Service]\nEnvironment=WAYEXPAND_BACKEND=\nEnvironment=WAYEXPAND_TERMINAL_APPS_ONLY=1\n",
    )?;
    step(&format!(
        "Prepared app-scoped evdev fallback for {} configured application IDs",
        raw_capture_app_count + terminal_app_count
    ));
    Ok(config_changed)
}

/// Configure browser-scoped evdev independently of IBus. This supports
/// applications whose input method does not expose verifiable surrounding
/// text, while retaining the explicit raw-capture consent and app-ID scope.
pub(crate) fn configure_evdev_apps_only(
    test_trigger: Option<&str>,
    verify_insertion: bool,
) -> Result<()> {
    let inventory = ServiceInventory::probe();
    if !inventory.installed(UserService::Evdev) {
        bail!("wayexpand-evdev.service is not installed; reinstall WayExpand before enabling the browser fallback");
    }
    require_evdev_consent("wayexpand setup --backend evdev --evdev-apps")?;

    let config_path = default_config_path();
    let active_config =
        Config::load(&config_path).map_err(|error| config_load_error(&config_path, error))?;
    if active_config.settings.compatibility_mode == wayexpand_core::CompatibilityMode::Off {
        bail!("WX-POLICY-001: evdev matching is disabled while compatibility_mode = \"off\". Review the raw-input and non-atomic replacement risks, then explicitly choose a supported compatibility mode in Settings > Engine or [settings] before retrying `wayexpand setup --backend evdev --evdev-apps`.");
    }

    let original_service = inventory.state(UserService::Evdev);
    let ibus_selected_before = wayexpand_backend_ibus::global_engine_selected();
    let ibus_generation_before = current_ibus_generation_marker();
    let mut config = ConfigMutationJournal::capture()?;
    let mut drop_in = PreparedFileJournal::capture(
        terminal_drop_in().context("cannot locate the systemd user directory")?,
    )?;
    let preparation = prepare_evdev_apps(&mut config, &mut drop_in);
    let applied = preparation.and_then(|config_changed| {
        if ibus_selected_before {
            if ibus_generation_before.is_none() {
                bail!("WX-IBUS-HANDOFF-001: IBus is selected, but its live configuration generation is unavailable; the evdev companion was not started. Check `wayexpand ibus status --json` and retry.");
            }
            wait_for_ibus_evdev_handoff(ibus_generation_before, config_changed)?;
        }
        enable_user_service(UserService::Evdev.unit())?;
        start_companion(UserService::Evdev)?;
        if verify_insertion {
            let trigger = test_trigger.ok_or_else(|| {
                anyhow::anyhow!("no bundled harmless tutorial is available for the optional evdev insertion test")
            })?;
            println!("The evdev route is technically ready. Setup will keep its configuration and service changes reversible until a real expansion is confirmed.");
            crate::setup::verify_route_trial(trigger, crate::commands::debug::setup_desktop_test)?;
        }
        Ok(())
    });
    if let Err(error) = applied {
        let mut rollback_errors = Vec::new();
        if let Err(restore_error) = drop_in.restore() {
            rollback_errors.push(format!("service drop-in: {restore_error}"));
        }
        if let Err(restore_error) = config.rollback() {
            rollback_errors.push(format!("configuration: {restore_error}"));
        }
        let _ = run_setup_command("systemctl", &["--user", "daemon-reload"]);
        if original_service.installed {
            let enable_action = if original_service.enabled {
                "enable"
            } else {
                "disable"
            };
            if !run_setup_command(
                "systemctl",
                &["--user", enable_action, UserService::Evdev.unit()],
            )
            .is_ok_and(|status| status.success())
            {
                rollback_errors.push("evdev service enablement".into());
            }
            let activity_action = if original_service.active {
                "start"
            } else {
                "stop"
            };
            if !run_setup_command(
                "systemctl",
                &["--user", activity_action, UserService::Evdev.unit()],
            )
            .is_ok_and(|status| status.success())
            {
                rollback_errors.push("evdev service activity".into());
            }
        }
        if rollback_errors.is_empty() {
            bail!("browser-scoped evdev setup failed: {error:#}. Configuration, drop-in, and prior service state were restored.");
        }
        bail!(
            "browser-scoped evdev setup failed: {error:#}. Rollback needs attention: {}",
            rollback_errors.join("; ")
        );
    }
    println!(
        "Evdev browser matching is configured and running for the listed browser application IDs."
    );
    println!("Raw keyboard observation remains global, including in password fields; insertion is non-atomic and has not been certified for every browser field.");
    Ok(())
}

/// Configure the explicitly selected uinput output for the raw-capture unit.
/// The output choice lives in a journaled per-unit drop-in so it cannot leak
/// into the other WayExpand services or the user's whole systemd manager.
pub(crate) fn configure_evdev_output_backend(output_backend: Option<&str>) -> Result<()> {
    let inventory = ServiceInventory::probe();
    if !inventory.installed(UserService::Evdev) {
        bail!("wayexpand-evdev.service is not installed; reinstall WayExpand before enabling uinput output");
    }
    let marker = crate::setup::evdev_consent_marker()
        .context("cannot locate the evdev consent marker: HOME is not set")?;
    if !marker.exists() {
        bail!("uinput output still requires explicit consent to global raw-keyboard capture. Review docs/BACKENDS_SENSITIVE_FIELDS.md, create the consent marker with the instructions from `wayexpand setup --backend evdev`, then retry.");
    }
    let config_path = default_config_path();
    let config =
        Config::load(&config_path).map_err(|error| config_load_error(&config_path, error))?;
    if config.settings.compatibility_mode == wayexpand_core::CompatibilityMode::Off {
        bail!("uinput output requires an explicitly enabled compatibility mode; automatic replacement remains off");
    }

    let expected_backend = output_backend.map(str::to_owned).unwrap_or_else(|| {
        wayexpand_backend_selection::default_evdev_output(
            &wayexpand_backend_selection::probe_capabilities(),
        )
        .name()
        .to_owned()
    });
    let output_path = evdev_output_drop_in().context("cannot locate the systemd user directory")?;
    let scope_path = terminal_drop_in().context("cannot locate the systemd user directory")?;
    let output_content = render_evdev_output_drop_in(output_backend).into_bytes();
    // Journal both related drop-ins before either changes. If setup is killed
    // between file replacement and service restart, normal transaction
    // recovery restores their exact prior contents and service state.
    crate::setup::start_route_service_with_managed_backend(
        UserService::Evdev.unit(),
        "evdev",
        Some(&expected_backend),
        vec![(output_path, Some(output_content)), (scope_path, None)],
    )?;
    println!("Evdev output backend {expected_backend} is configured. The raw-capture consent marker remains required; partial output is never replayed.");
    Ok(())
}

/// Apply the explicit browser-fallback opt-in without replacing a user's
/// configured app scope. Returns whether config changed and whether common
/// browser IDs were seeded.
fn apply_evdev_browser_defaults(config: &mut Config) -> (bool, bool) {
    let is_legacy_default = config.settings.raw_capture_apps.len()
        == LEGACY_DEFAULT_BROWSER_APPS.len()
        && config
            .settings
            .raw_capture_apps
            .iter()
            .zip(LEGACY_DEFAULT_BROWSER_APPS)
            .all(|(configured, legacy)| configured == legacy);
    let seeded_defaults = if config.settings.raw_capture_apps.is_empty() || is_legacy_default {
        config.settings.raw_capture_apps = DEFAULT_BROWSER_APPS
            .iter()
            .map(|app| (*app).to_owned())
            .collect();
        true
    } else {
        false
    };
    let was_enabled = config.settings.raw_capture_fallback_enabled;
    config.settings.raw_capture_fallback_enabled = true;
    if !was_enabled {
        enable_default_clipboard_paste(config);
    }
    (seeded_defaults || !was_enabled, seeded_defaults)
}

/// Enable and (re)start `service`, recording it for rollback when setup is
/// what enabled it.
fn start_companion(service: UserService) -> Result<()> {
    let expected_backend = if service == UserService::Evdev {
        wayexpand_backend_selection::default_evdev_output(
            &wayexpand_backend_selection::probe_capabilities(),
        )
        .name()
    } else {
        "libei"
    };
    start_companion_with_backend(service, expected_backend)
}

fn start_companion_with_backend(service: UserService, expected_backend: &str) -> Result<()> {
    let unit = service.unit();
    enable_user_service(unit)?;
    // Pick up a changed drop-in or binary in an already running unit. A
    // successful ActiveState probe alone does not prove this restart took
    // effect or that the intended daemon build/config/backend is serving.
    let restart = run_setup_command("systemctl", &["--user", "restart", unit])?;
    if !restart.success() {
        bail!("systemd failed to restart {unit}; see `journalctl --user -u {unit} -n 50`");
    }
    // The companion's libei output may wait on the same desktop permission
    // prompt as any other route, so it gets the same allowance.
    use crate::setup_service::{ReadinessPoll, RouteReadiness};
    let outcome = crate::setup_service::wait_for_readiness(|| {
        if crate::setup_service::unit_failed(unit) {
            return ReadinessPoll::GaveUp("the service exited".into());
        }
        if !service_active(unit) {
            return ReadinessPoll::Waiting {
                reason: "service is not active".to_owned(),
                authorization_required: false,
            };
        }
        let response = match crate::doctor::status::read_daemon_status() {
            Ok(response) => response,
            Err(error) => {
                return ReadinessPoll::Waiting {
                    reason: format!("daemon control status is unavailable: {error}"),
                    authorization_required: false,
                }
            }
        };
        let authorization_required = crate::setup_service::status_awaits_authorization(
            &wayexpand_core::DaemonStatus::parse(&response),
        );
        let status = match crate::doctor::status::status_as_json(&response) {
            Ok(status) => status,
            Err(error) => {
                return ReadinessPoll::Waiting {
                    reason: error.to_string(),
                    authorization_required,
                }
            }
        };
        match companion_readiness_with_backend(service, &status, expected_backend) {
            RouteReadiness::Ready { .. } | RouteReadiness::AwaitingCompatibleApplication { .. } => {
                ReadinessPoll::Ready(())
            }
            RouteReadiness::ConnectedButBlocked {
                reason,
                remediation,
            } => ReadinessPoll::Failed(anyhow::anyhow!("{reason}; {remediation}")),
            RouteReadiness::Waiting { reason, .. } => ReadinessPoll::Waiting {
                reason,
                authorization_required,
            },
        }
    })?;
    if let Err(readiness_detail) = outcome {
        bail!(
            "{unit} restart completed, but daemon readiness verification failed: {readiness_detail}; see `journalctl --user -u {unit} -n 50`{}",
            if service == UserService::Evdev {
                " (it needs /dev/input access: scripts/install-evdev-permissions.sh)"
            } else {
                ""
            }
        );
    }

    let mut checked_at: Option<std::time::Instant> = None;
    let mut engine_error: Option<String> = None;
    let engine_outcome = crate::setup_service::wait_for_readiness(|| {
        if checked_at.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(2)) {
            engine_error = ibus_engine_readiness_error(&chain::diagnose());
            checked_at = Some(std::time::Instant::now());
        }
        match &engine_error {
            None => crate::setup_service::ReadinessPoll::Ready(()),
            Some(reason) => crate::setup_service::ReadinessPoll::Waiting {
                reason: reason.clone(),
                authorization_required: false,
            },
        }
    })?;
    if let Err(reason) = engine_outcome {
        bail!("{unit} is connected, but the IBus capture engine is not ready: {reason}; select WayExpand in the desktop input-source controls and rerun `wayexpand ibus status`");
    }

    if service == UserService::Evdev {
        if let Ok(response) = crate::doctor::status::read_daemon_status() {
            if let Ok(status) = crate::doctor::status::status_as_json(&response) {
                if let crate::setup_service::RouteReadiness::AwaitingCompatibleApplication {
                    reason,
                } = companion_readiness(service, &status)
                {
                    println!("WayExpand is connected. Open one of your configured applications to test your first expansion ({reason}).");
                }
            }
        }
    }
    Ok(())
}

/// Stop capture daemons that would expand everywhere next to IBus.
fn ibus_companion_is(service: UserService, companion: CompanionService) -> bool {
    matches!(
        (service, companion),
        (UserService::Evdev, CompanionService::Terminals)
            | (UserService::Control, CompanionService::Control)
    )
}

fn ibus_services_to_disable(
    inventory: &ServiceInventory,
    companion: CompanionService,
) -> Vec<(UserService, crate::services::UnitState)> {
    UserService::ALL
        .into_iter()
        .filter(|service| !ibus_companion_is(*service, companion))
        .filter_map(|service| {
            let state = inventory.state(service);
            (state.installed && (state.enabled || state.active)).then_some((service, state))
        })
        .collect()
}

fn disable_competing_unit(
    service: UserService,
    state: &crate::services::UnitState,
    mut run: impl FnMut(&[&str]) -> Result<bool>,
) -> Result<()> {
    let unit = service.unit();
    if state.active {
        let command = if state.enabled {
            vec!["--user", "disable", "--now", unit]
        } else {
            vec!["--user", "stop", unit]
        };
        if !run(&command)? {
            bail!("could not stop {unit}");
        }
    } else if !run(&["--user", "disable", unit])? {
        bail!("could not disable inactive but enabled {unit}");
    }
    // `enabled-runtime` is a real next-login topology choice. Clear both
    // scopes for enabled units; this also removes a runtime override when
    // systemd reports only persistent enablement.
    if state.enabled && !run(&["--user", "disable", "--runtime", unit])? {
        bail!("could not remove runtime enablement for {unit}");
    }
    Ok(())
}

/// Reconcile every installed daemon to the IBus companion topology. This
/// includes inactive-but-enabled services and the control-only unit, whose
/// Conflicts= relationship stops it at runtime but does not disable it.
fn stop_global_capture(options: IbusSetupOptions, companion: CompanionService) -> Result<()> {
    let inventory = ServiceInventory::probe();
    for (service, state) in ibus_services_to_disable(&inventory, companion) {
        let unit = service.unit();
        if state.active {
            println!("  {unit} conflicts with the selected IBus setup and is currently active.");
        } else {
            println!(
                "  {unit} is inactive but enabled; disabling it prevents a second route starting at login."
            );
        }
        let stop = !state.active
            || options.assume_yes
            || prompt_yes_no(&format!("  Stop and disable {unit}? [Y/n] "), true)?;
        if stop {
            disable_competing_unit(service, &state, |arguments| {
                run_setup_command("systemctl", arguments).map(|status| status.success())
            })?;
            let after = ServiceInventory::probe().state(service);
            if after.active || after.enabled {
                bail!("{unit} did not become inactive and disabled; refusing to activate the selected IBus topology");
            }
            step(&format!("Disabled conflicting service {unit}"));
        } else {
            bail!("{unit} conflicts with the selected IBus topology; stop it or cancel setup");
        }
    }
    Ok(())
}

/// Whether rollback may restart a capture service that setup stopped. Only
/// when the IBus route was rolled back without failures, and either IBus is
/// no longer selected or the configuration (terminal preedit included) was
/// restored: an empty failure list after "restoring" WayExpand as the
/// previous engine proves nothing, and with preedit still on, evdev and IBus
/// would both expand terminal triggers. Restoring the pre-setup state of
/// both, with the pre-setup configuration, is still allowed.
/// `settings_restored` covers the configuration and the evdev terminal-scope
/// drop-in: without the drop-in, a restarted evdev service would capture in
/// every application beside IBus.
fn capture_may_restart(
    route_restored: bool,
    ibus_still_selected: bool,
    settings_restored: bool,
) -> bool {
    route_restored && (!ibus_still_selected || settings_restored)
}

/// WX-1229B-01: move expansion ownership to IBus with one owner at every
/// point. Competing capture services are stopped, and verified inactive and
/// disabled, before any setting gives IBus more fields (terminal preedit)
/// and before IBus is selected. Every change here is journaled, and
/// rollback deactivates the IBus route and restores these settings before
/// it restarts a stopped service.
fn hand_over_to_ibus(
    options: IbusSetupOptions,
    companion: CompanionService,
    transaction: &mut SetupTransaction,
) -> Result<()> {
    stop_global_capture(options, companion)?;
    let mut terminal_scope_retired = false;
    if companion != CompanionService::Terminals {
        let prepared = transaction
            .prepared_file
            .as_mut()
            .expect("terminal drop-in journal captured");
        if prepared.remove_if_original_bytes_match(terminal_scope_drop_in_contents())? {
            terminal_scope_retired = true;
            step("Removed the previous managed evdev terminal scope while selecting IBus");
            if !run_setup_command("systemctl", &["--user", "daemon-reload"])?.success() {
                bail!("could not reload the systemd user manager after removing the evdev terminal scope");
            }
        }
    }
    let fallback = disable_ibus_evdev_fallback(&mut transaction.config)?;
    // A retired route that served `terminal_apps` hands them to IBus, which
    // holds a possible trigger as preedit, so terminals keep expanding.
    let retired_terminals = terminal_scope_retired || fallback.served_terminals;
    if options.terminals || retired_terminals {
        enable_ibus_terminals(&mut transaction.config, options.terminals)?;
    }
    Ok(())
}

/// Phases 3 and 4: change the session, then verify it.
fn activate_and_verify(
    options: IbusSetupOptions,
    companion: CompanionService,
    ibus_generation_before: Option<IbusGenerationMarker>,
    evdev_handoff_config_changed: bool,
    snapshot: &mut SessionSnapshot,
) -> Result<()> {
    let desktop = IbusDesktop::detect();
    if desktop == IbusDesktop::KdeWayland {
        route_kde_to_ibus(snapshot)?;
    }
    // A healthy registry needs no IBus restart. New component manifests do
    // require a refresh, which is controlled and verified before selection.
    refresh_ibus_component_registry(desktop)?;
    add_to_preload_engines(
        snapshot.preload_engines.as_deref(),
        &mut snapshot.preload_engines_after,
    )?;
    restart_stale_engine();
    step("Selecting WayExpand as the active input method");
    let gnome_managed_source = gnome_selects_ibus_engine_through_shell(IbusDesktop::detect());
    if gnome_managed_source {
        crate::gnome_input_sources::Snapshot::register_and_activate(
            &mut snapshot.gnome_input_sources,
        )
        .context("GNOME input-source settings are unavailable; refusing partial IBus setup")?;
        step("Registered and activated WayExpand in GNOME input sources");
    } else {
        // GNOME's InputSourceManager owns IBus activation. Sending a second
        // SetGlobalEngine request here races Shell's asynchronous activation
        // and can cancel it, leaving WayExpand selected without a live engine.
        let _ = run_setup_command("ibus", &["engine", "wayexpand"]);
    }
    ensure_ibus_engine_selected(gnome_managed_source)?;
    match companion {
        CompanionService::Terminals => {
            wait_for_ibus_evdev_handoff(ibus_generation_before, evdev_handoff_config_changed)?;
            step(if options.evdev_apps {
                "Starting the app-scoped evdev daemon"
            } else {
                "Starting the terminal-scoped evdev daemon"
            });
            start_companion(UserService::Evdev)?;
        }
        CompanionService::Control => {
            step("Starting wayexpand-control.service for quick insert and hotkeys");
            start_companion(UserService::Control)?;
        }
        CompanionService::None => {}
    }
    // Phase 4: verify with the same checks `wayexpand ibus status` runs.
    let report = chain::diagnose();
    if desktop == IbusDesktop::Gnome {
        let failed = gnome_activation_failures(&report);
        if !failed.is_empty() {
            bail!(
                "WX-GNOME-IBUS-ACTIVATION: WayExpand did not remain active in the GNOME session: {}",
                failed.join("; ")
            );
        }
    }
    if let Some(readiness_error) = ibus_engine_readiness_error(&report) {
        bail!("IBus engine readiness failed: {readiness_error}");
    }
    if let Some(failure) = report.first_route_failure() {
        bail!(
            "verification failed at \"{}\": {}{}",
            failure.title,
            failure.detail,
            failure
                .fix
                .as_deref()
                .map(|fix| format!(" (fix: {fix})"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

/// Repair only GNOME's persistent WayExpand source and activate it. This is
/// deliberately separate from full IBus setup and records the old values so
/// selection failure cannot leave a partial GNOME source mutation behind.
pub(crate) fn repair_gnome_input_source() -> Result<()> {
    if IbusDesktop::detect() != IbusDesktop::Gnome {
        bail!("GNOME input-source repair must run inside a GNOME session");
    }
    if !wayexpand_backend_ibus::engine_available() {
        bail!("the WayExpand IBus engine is not registered; run `wayexpand setup --backend ibus` first");
    }
    // This command changes both the persistent GNOME source list and the
    // active session source. Serialize it with route setup and recover an
    // interrupted setup before taking the rollback snapshot.
    let _setup_lock = crate::setup_transaction::acquire_recovered_setup_lock()?;
    // `ibus engine` can print the active default-layout engine and still exit
    // nonzero; use the route probe for WayExpand before relying on exit status.
    let previous_engine = if wayexpand_backend_ibus::global_engine_selected() {
        Some("wayexpand".to_owned())
    } else {
        command_output_with_status("ibus", &["engine"])
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let mut snapshot = SessionSnapshot {
        ibus_daemon_was_running: true,
        global_engine: previous_engine,
        ..SessionSnapshot::default()
    };
    let activation = (|| -> Result<()> {
        crate::gnome_input_sources::Snapshot::register_and_activate(
            &mut snapshot.gnome_input_sources,
        )?;
        // Let Shell finish its asynchronous source activation before falling
        // back to IBus directly; concurrent selection requests can cancel.
        ensure_ibus_engine_selected(true)?;
        let report = chain::diagnose();
        let failed = gnome_activation_failures(&report);
        if !failed.is_empty() {
            bail!(
                "WX-GNOME-IBUS-ACTIVATION: WayExpand did not remain active in the GNOME session: {}",
                failed.join("; ")
            );
        }
        Ok(())
    })();
    if let Err(error) = activation {
        let failures = snapshot.rollback_with(
            None,
            |program, arguments| {
                run_setup_command(program, arguments).is_ok_and(|status| status.success())
            },
            |program, arguments| {
                if program == "ibus" && arguments == ["engine"] {
                    command_output_with_status(program, arguments).map(|(_, output)| output)
                } else {
                    command_output(program, arguments)
                }
            },
        );
        bail!(
            "GNOME source repair failed ({error}); prior settings were restored{}",
            if failures.is_empty() {
                String::new()
            } else {
                format!(" with rollback issues: {}", failures.join(", "))
            }
        );
    }
    Ok(())
}

pub(crate) fn configure_ibus(options: IbusSetupOptions, test_trigger: Option<&str>) -> Result<()> {
    let inventory = ServiceInventory::probe();
    println!("Checking what the IBus route needs…");
    let companion = preflight(options, &inventory)?;
    step("Preflight passed");
    // Journal installation and persistent configuration before the first
    // mutation; activation state is captured immediately before it changes.
    let mut transaction = SetupTransaction::capture()?;
    let preparation = (|| -> Result<bool> {
        if let Some(legacy) = transaction.legacy_plasma_environment.as_mut() {
            if legacy.apply()? {
                println!("Removed the obsolete WayExpand GTK/Qt overrides for Plasma Wayland; log out and back in before testing so KWin and the D-Bus session restart with clean input-method settings.");
            }
        }
        let authorization_required = ensure_replacement_consent(options, &mut transaction.config)?;
        if authorization_required {
            return Ok(true);
        }
        // Settings that change which route expands where (the evdev
        // fallback, its terminal scope, IBus terminal preedit) are changed
        // only after competing capture has stopped; see `hand_over_to_ibus`.
        if transaction
            .prepared_file
            .as_ref()
            .is_some_and(|prepared| prepared.attempted)
            && !run_setup_command("systemctl", &["--user", "daemon-reload"])?.success()
        {
            bail!("could not reload the systemd user manager after updating the IBus companion drop-in");
        }
        install_component(
            &mut transaction.component,
            &mut transaction.shared_engine,
            options,
        )?;
        if companion == CompanionService::Terminals {
            let prepared = transaction
                .prepared_file
                .as_mut()
                .expect("evdev drop-in journal captured");
            if options.terminals {
                transaction.evdev_handoff_config_changed |=
                    prepare_terminals(&mut transaction.config, prepared)?;
            }
            if options.evdev_apps {
                transaction.evdev_handoff_config_changed |=
                    prepare_evdev_apps(&mut transaction.config, prepared)?;
            }
        }
        Ok(authorization_required)
    })();
    let replacement_authorization_required = match preparation {
        Ok(required) => required,
        Err(error) => {
            let rollback = transaction.rollback();
            let summary = transaction_rollback_summary(rollback);
            bail!("setup preparation failed: {error}\n{summary}");
        }
    };
    if replacement_authorization_required {
        println!("SETUP INCOMPLETE: WX-POLICY-001");
        println!("Text replacement remains disabled by policy. IBus registration, input-source activation, and service changes were not performed.");
        println!("Required user action: review and authorize compatibility_mode = \"tracked-focus\" under [settings], then rerun `wayexpand setup --backend ibus`.");
        bail!("WX-POLICY-001: explicit replacement authorization is required before IBus setup can continue");
    }

    // The Shell extension is needed for GNOME's live source and layout
    // integration. Install/enable it only after the IBus route passed
    // preflight and the user has authorized replacement when required.
    if !replacement_authorization_required && IbusDesktop::detect() == IbusDesktop::Gnome {
        match crate::gnome_extension::setup_gnome_window_tracker() {
            crate::gnome_extension::SetupOutcome::Ready(extension_transaction) => {
                transaction.gnome_extension = Some(extension_transaction);
            }
            crate::gnome_extension::SetupOutcome::SessionRestartRequired(extension_transaction) => {
                transaction.gnome_extension = Some(extension_transaction);
                let config_path = default_config_path();
                // A continuation already pending means this run is itself the
                // resume. Reopening automatically again could repeat at every
                // login, so a second pause falls back to the manual card.
                let already_resuming =
                    wayexpand_core::gnome_ibus_setup_resume_transaction_pending(&config_path);
                let resume_marker_durability_uncertain = match persist_gnome_setup_resume(
                    true,
                    &config_path,
                    options,
                ) {
                    Ok(()) => false,
                    Err(error) if error.marker_is_visible() => {
                        println!("WARNING: {error}");
                        true
                    }
                    Err(error) => {
                        let rollback = transaction.rollback();
                        let summary = transaction_rollback_summary(rollback);
                        bail!("WX-GNOME-SESSION-RESTART-001: GNOME requires a logout/login, but WayExpand could not save the resume marker: {error}. The extension may remain installed or enabled; run `wayexpand doctor --gnome` and retry setup manually.\n{summary}");
                    }
                };
                println!("SETUP RESULT: ACTION REQUIRED");
                println!("{}", wayexpand_core::SETUP_PAUSED_FOR_LOGOUT_LINE);
                println!("The verified extension build is installed and enabled. IBus activation has not started.");
                println!("Next: log out of GNOME and log back in. Setup then finishes in WayExpand, or run `wayexpand setup` to finish it here. Nothing you have not already approved is changed without asking.");
                if resume_marker_durability_uncertain {
                    println!("If setup does not resume after login, run `wayexpand setup --backend ibus` manually; the extension is already installed.");
                }
                for change in transaction.retained_prepared_changes() {
                    println!("  Prepared change: {change}");
                }
                // This is an intentional prepared state: GNOME must load the
                // complete, verified extension at the next login before the
                // remaining IBus activation can proceed.
                transaction.commit()?;
                install_finish_setup_reopen(already_resuming, &config_path);
                bail!("WX-GNOME-SESSION-RESTART-001: restart the GNOME session to continue setup");
            }
            crate::gnome_extension::SetupOutcome::Unavailable => {
                let rollback = transaction.rollback();
                let summary = transaction_rollback_summary(rollback);
                bail!("WX-GNOME-EXTENSION-001: GNOME extension readiness could not be verified; IBus preparation was rolled back where possible. The extension may remain installed or enabled; run `wayexpand doctor --gnome` for its exact state.\n{summary}");
            }
        }
        match crate::gnome_input_sources::Snapshot::capture() {
            Ok(snapshot) => transaction.gnome_input_sources_original = Some(snapshot),
            Err(error) => {
                let rollback = transaction.rollback();
                let summary = transaction_rollback_summary(rollback);
                bail!("WX-GNOME-INPUT-SOURCE-001: could not capture GNOME's active input source before setup: {error}. IBus preparation was rolled back where possible.{}\n{summary}", gnome_extension_retention_note());
            }
        }
    }

    // Capture live session state after inert preparation, just before it
    // changes. The transaction still owns the installation/config snapshots.
    let service_snapshot = ServiceInventory::probe();
    let session_snapshot = SessionSnapshot::capture(
        &service_snapshot,
        transaction.gnome_input_sources_original.clone(),
    );
    transaction.session = match session_snapshot {
        Ok(snapshot) => Some(snapshot),
        Err(error) => {
            let rollback = transaction.rollback();
            let summary = transaction_rollback_summary(rollback);
            bail!(
                "could not snapshot session state before activation: {error}.{}\n{summary}",
                gnome_extension_retention_note()
            );
        }
    };
    if let Err(error) = hand_over_to_ibus(options, companion, &mut transaction) {
        let rollback = transaction.rollback();
        let summary = transaction_rollback_summary(rollback);
        bail!(
            "IBus setup could not take over expansion: {error}.{}\n{summary}",
            gnome_extension_retention_note()
        );
    }
    if let Err(error) = activate_and_verify(
        options,
        companion,
        transaction.ibus_generation_before,
        transaction.evdev_handoff_config_changed,
        transaction
            .session
            .as_mut()
            .expect("session snapshot captured"),
    ) {
        let rollback = transaction.rollback();
        let summary = transaction_rollback_summary(rollback);
        bail!(
            "IBus activation failed: {error}.{}\n{summary}",
            gnome_extension_retention_note()
        );
    }
    println!();
    let report = chain::diagnose();
    let status = crate::doctor::status::read_daemon_status()
        .ok()
        .and_then(|response| crate::doctor::status::status_as_json(&response).ok());
    let overlap = crate::commands::ibus::RouteOverlap::from_status(status.as_ref());
    crate::commands::ibus::print_report(&report, &overlap);
    println!();
    if replacement_authorization_required {
        println!("SETUP INCOMPLETE: WX-POLICY-001");
        println!("IBus was configured and activated, but text replacement is disabled by policy.");
        println!("Required user action: review and authorize compatibility_mode = \"tracked-focus\" under [settings], then rerun `wayexpand setup --backend ibus`.");
        let retained = transaction.retained_prepared_changes();
        if !retained.is_empty() {
            println!("Prepared changes retained by this policy-limited setup:");
            for change in retained {
                println!("  - {change}");
            }
        }
        transaction.commit()?;
        bail!("WX-POLICY-001: IBus is active, but replacement authorization is required before expansions can work")
    }
    if let Some(problem_id) = setup_route_failure_problem_id(&report, &overlap) {
        let rollback = transaction.rollback();
        let summary = transaction_rollback_summary(rollback);
        println!("SETUP RESULT: ACTION REQUIRED ({problem_id})");
        if let Some(failure) = report.first_route_failure() {
            println!("A required route check failed: {}.", failure.title);
            if let Some(fix) = &failure.fix {
                println!("Repair: {fix}");
            }
        } else {
            println!("Another global WayExpand capture route overlaps the selected IBus route.");
            let control_installed = crate::services::ServiceInventory::probe()
                .installed(crate::services::UserService::Control);
            if let Some((_, _, Some(fix))) = overlap.finding(true, control_installed) {
                println!("Repair: {fix}");
            }
        }
        bail!("{problem_id}: IBus setup did not pass route verification. {summary}")
    }
    if !options.verify_insertion && !options.real_insertion_verified {
        println!(
            "IBus is configured and active; awaiting the first real target-app insertion test."
        );
        println!("To complete the first-run check, run `wayexpand ibus watch`, switch to a test application, and type a harmless trigger.");
    }
    println!("App-scoped evdev fallback beside IBus is unavailable until runtime ownership is coordinated; IBus remains the sole expansion owner.");
    if options.verify_insertion && !options.real_insertion_verified {
        let Some(trigger) = test_trigger else {
            let rollback = transaction.rollback();
            let summary = transaction_rollback_summary(rollback);
            bail!("WX-SETUP-TEST-001: no bundled harmless tutorial is available for the optional first-run test; IBus activation was rolled back.\n{summary}");
        };
        println!("IBus is technically ready. It will replace the previous route only after a real expansion is confirmed.");
        if let Err(error) =
            crate::setup::verify_route_trial(trigger, crate::commands::debug::setup_desktop_test)
        {
            let rollback = transaction.rollback();
            let summary = transaction_rollback_summary(rollback);
            bail!("{error:#}; IBus setup was rolled back.\n{summary}");
        }
    }
    if options.real_insertion_verified || options.verify_insertion {
        println!("IBus actual target-app insertion: user-confirmed for the tested application.");
    } else {
        println!(
            "IBus configured and technically ready; actual text insertion remains unverified."
        );
    }
    transaction.commit()?;
    let preedit_enabled = Config::load_versioned(default_config_path())
        .is_ok_and(|loaded| loaded.config.settings.ibus_terminal_preedit);
    if let Some(note) = terminal_expansion_note(preedit_enabled) {
        println!("{note}");
    }
    Ok(())
}

/// The optional terminal step after IBus setup. Without it a new user sees
/// expansion work in an editor and not in their terminal, and cannot tell an
/// unsupported application from a failed installation.
fn terminal_expansion_note(preedit_enabled: bool) -> Option<&'static str> {
    (!preedit_enabled).then_some(
        "Optional, terminals: GNOME Terminal, Ptyxis and other VTE terminals give IBus no text before the cursor, so WayExpand does not expand there by default. To try experimental terminal support, run `wayexpand setup --backend ibus --terminals` (it also covers Konsole and other terminals in `terminal_apps`), or turn on \"Expand in terminals through IBus\" in WayExpand's settings (`ibus_terminal_preedit = true` under `[settings]`). If a snippet does not expand somewhere, `wayexpand why` tells an unsupported application apart from a setup problem.",
    )
}

/// Until IBus and evdev share an acknowledged runtime ownership protocol,
/// selecting IBus disables the complementary capture permission in the
/// shared config. The service transaction also disables any previously
/// enabled evdev companion, so neither backend can match the same app.
/// What retiring the app-scoped evdev fallback changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FallbackRetired {
    /// The setting was on and has been turned off.
    changed: bool,
    /// The retired fallback served a non-empty `terminal_apps`.
    served_terminals: bool,
}

fn disable_ibus_evdev_fallback(journal: &mut ConfigMutationJournal) -> Result<FallbackRetired> {
    disable_ibus_evdev_fallback_at(journal, &default_config_path())
}

/// Turn the app-scoped evdev fallback off. This never turns IBus terminal
/// preedit on: that happens only after the evdev service has stopped.
fn disable_ibus_evdev_fallback_at(
    journal: &mut ConfigMutationJournal,
    path: &Path,
) -> Result<FallbackRetired> {
    let loaded = Config::load_versioned(path).map_err(|error| config_load_error(path, error))?;
    if !loaded.config.settings.raw_capture_fallback_enabled {
        return Ok(FallbackRetired {
            changed: false,
            served_terminals: false,
        });
    }
    let mut config = loaded.config.clone();
    config.settings.raw_capture_fallback_enabled = false;
    let served_terminals = !config.settings.terminal_apps.is_empty();
    config.validate().map_err(|error| {
        config_error(format!(
            "configuration invalid after disabling IBus fallback: {}",
            error.safe_summary()
        ))
    })?;
    journal.ensure_no_intervening_edit(&loaded.revision)?;
    journal.write_attempted = true;
    let revision = Config::apply_mutation_if_revision_matches(
        path,
        &loaded.revision,
        wayexpand_core::ConfigMutation::ReplaceConfig(config),
    )
    .map_err(|error| {
        config_error(format!(
            "could not disable uncoordinated IBus fallback: {}",
            error.safe_summary()
        ))
    })?;
    journal.note_write(revision);
    step("Disabled the app-scoped evdev companion; IBus is the sole expansion owner");
    Ok(FallbackRetired {
        changed: true,
        served_terminals,
    })
}

const IBUS_TERMINALS_STEP: &str = "Terminals in terminal_apps now expand through IBus itself (ibus_terminal_preedit = true): a possible trigger is held at the cursor until it expands, so nothing has to be deleted";

/// Expand in `terminal_apps` through IBus itself (`ibus_terminal_preedit`).
/// `fill_defaults` (`--terminals`) lists the common terminals when the list
/// is empty; a retired route's terminals are kept as they were. Called only
/// once no other route expands in terminals.
fn enable_ibus_terminals(journal: &mut ConfigMutationJournal, fill_defaults: bool) -> Result<()> {
    enable_ibus_terminals_at(journal, &default_config_path(), fill_defaults)
}

fn enable_ibus_terminals_at(
    journal: &mut ConfigMutationJournal,
    path: &Path,
    fill_defaults: bool,
) -> Result<()> {
    let path = path.to_owned();
    let loaded = Config::load_versioned(&path).map_err(|error| config_load_error(&path, error))?;
    let mut config = loaded.config.clone();
    if config.settings.terminal_apps.is_empty() && !fill_defaults {
        return Ok(());
    }
    if config.settings.terminal_apps.is_empty() {
        config.settings.terminal_apps = DEFAULT_TERMINAL_APPS
            .iter()
            .map(|app| (*app).to_owned())
            .collect();
    }
    config.settings.ibus_terminal_preedit = true;
    if config.settings == loaded.config.settings {
        step("Terminals in terminal_apps already expand through IBus");
        return Ok(());
    }
    config.validate().map_err(|error| {
        config_error(format!(
            "configuration invalid after edit: {}",
            error.safe_summary()
        ))
    })?;
    journal.ensure_no_intervening_edit(&loaded.revision)?;
    journal.write_attempted = true;
    let revision = Config::apply_mutation_if_revision_matches(
        &path,
        &loaded.revision,
        wayexpand_core::ConfigMutation::ReplaceConfig(config),
    )
    .map_err(|error| {
        config_error(format!(
            "could not save configuration: {}",
            error.safe_summary()
        ))
    })?;
    journal.note_write(revision);
    step(IBUS_TERMINALS_STEP);
    Ok(())
}

/// Browsers on evdev beside IBus would need two expansion owners to agree at
/// every keystroke, which is not coordinated; terminals go through IBus
/// itself instead (`--terminals`).
pub(crate) fn require_coordinated_ibus_fallback(evdev_apps: bool) -> Result<()> {
    if evdev_apps {
        bail!("WX-IBUS-FALLBACK-OWNERSHIP-001: app-scoped evdev fallback beside IBus is unavailable because runtime ownership is not coordinated atomically. Set up IBus alone (add --terminals to expand in terminals through IBus), or choose a standalone evdev route; WayExpand will not enable two independent expansion owners.");
    }
    Ok(())
}

fn setup_route_failure_problem_id(
    report: &chain::IbusChainReport,
    overlap: &crate::commands::ibus::RouteOverlap,
) -> Option<&'static str> {
    if let Some(check) = report.first_route_failure() {
        return Some(check.problem_id.unwrap_or("WX-IBUS-SETUP-001"));
    }
    let ibus_active = report
        .check("selected")
        .is_some_and(|check| check.state == chain::IbusCheckState::Pass);
    (ibus_active
        && matches!(
            overlap,
            crate::commands::ibus::RouteOverlap::Everywhere { .. }
        ))
    .then_some("WX-IBUS-SETUP-002")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn setup_offers_terminal_support_only_while_it_is_off() {
        let note = terminal_expansion_note(false).unwrap();
        assert!(note.contains("ibus_terminal_preedit = true"));
        assert!(note.contains("Expand in terminals through IBus"));
        assert!(note.contains("wayexpand why"));
        assert_eq!(terminal_expansion_note(true), None);
    }

    #[test]
    fn evdev_output_drop_in_scopes_backend_and_clears_stale_choices() {
        let uinput = render_evdev_output_drop_in(Some("uinput"));
        assert!(uinput.contains("Environment=WAYEXPAND_BACKEND=uinput"));
        assert!(!uinput.contains("WAYEXPAND_TERMINAL_APPS_ONLY"));
        let automatic = render_evdev_output_drop_in(None);
        assert!(automatic.contains("Environment=WAYEXPAND_BACKEND=\n"));
        assert!(!automatic.contains("Environment=WAYEXPAND_BACKEND=uinput"));
        assert_ne!(TERMINAL_DROP_IN, EVDEV_OUTPUT_DROP_IN);
    }

    #[test]
    fn legacy_output_only_drop_in_is_not_mistaken_for_terminal_scope() {
        let directory = env::temp_dir().join(format!(
            "wayexpand-scope-detection-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(TERMINAL_DROP_IN);
        fs::write(&path, render_evdev_output_drop_in(Some("uinput"))).unwrap();
        assert!(!terminal_scope_drop_in_enabled(&path));
        fs::write(
            &path,
            "[Service]\nEnvironment=WAYEXPAND_TERMINAL_APPS_ONLY=1\n",
        )
        .unwrap();
        assert!(terminal_scope_drop_in_enabled(&path));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ibus_setup_rejects_the_uncoordinated_evdev_app_companion() {
        // Browsers on evdev beside IBus would be a second owner. Terminals
        // (`--terminals`) expand through IBus itself and are not refused.
        let applications = require_coordinated_ibus_fallback(true)
            .unwrap_err()
            .to_string();
        assert!(applications.contains("WX-IBUS-FALLBACK-OWNERSHIP-001"));
        assert!(applications.contains("--terminals"));
        assert!(require_coordinated_ibus_fallback(false).is_ok());
    }

    #[test]
    fn capture_stays_stopped_while_ibus_remains_selected_with_changed_settings() {
        // A non-WayExpand engine restored: capture may return.
        assert!(capture_may_restart(true, false, false));
        // WayExpand was the previous engine, so IBus stays live; capture
        // returns only with the pre-setup configuration back.
        assert!(capture_may_restart(true, true, true));
        assert!(!capture_may_restart(true, true, false));
        // A failed route rollback always holds capture back.
        assert!(!capture_may_restart(false, false, true));
    }

    /// A configuration edit the user saves during setup is never folded
    /// into a setup write, so rollback (which restores the whole original
    /// source) cannot undo it.
    #[test]
    fn setup_never_overwrites_an_edit_saved_during_setup() {
        use std::os::unix::fs::PermissionsExt;

        let directory = env::temp_dir().join(format!(
            "wayexpand-ibus-intervening-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("expansions.toml");
        let write = |source: &str| {
            fs::write(&path, source).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write("[settings]\nraw_capture_fallback_enabled = true\nterminal_apps = [\"org.kde.konsole\"]\n");
        let mut journal = ConfigMutationJournal::capture_at(path.clone()).unwrap();
        // The user saves a snippet while components install.
        let edited = "[settings]\nraw_capture_fallback_enabled = true\nterminal_apps = [\"org.kde.konsole\"]\n\n[[expansion]]\nid = \"3f0c1d9e-2f43-4b55-9a77-1c2d3e4f5a6b\"\ntrigger = \";new\"\nreplacement = \"saved during setup\"\n";
        write(edited);
        assert!(disable_ibus_evdev_fallback_at(&mut journal, &path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);
        // Rollback leaves the user's file alone.
        let _ = journal.rollback();
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);

        // Also after a setup write: an edit between two setup writes.
        write("[settings]\nraw_capture_fallback_enabled = true\nterminal_apps = [\"org.kde.konsole\"]\n");
        let mut journal = ConfigMutationJournal::capture_at(path.clone()).unwrap();
        disable_ibus_evdev_fallback_at(&mut journal, &path).unwrap();
        let mut after_first = fs::read_to_string(&path).unwrap();
        after_first.push_str("\n[[expansion]]\nid = \"3f0c1d9e-2f43-4b55-9a77-1c2d3e4f5a6b\"\ntrigger = \";new\"\nreplacement = \"saved during setup\"\n");
        write(&after_first);
        assert!(enable_ibus_terminals_at(&mut journal, &path, false).is_err());
        assert!(journal.rollback().is_err(), "rollback reports what it left");
        assert_eq!(fs::read_to_string(&path).unwrap(), after_first);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn retiring_the_evdev_companion_moves_terminals_to_ibus_reversibly() {
        use std::os::unix::fs::PermissionsExt;

        let directory = env::temp_dir().join(format!(
            "wayexpand-ibus-terminals-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("expansions.toml");
        let write = |source: &str| {
            fs::write(&path, source).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write("[settings]\nraw_capture_fallback_enabled = true\nterminal_apps = [\"org.kde.konsole\"]\n");
        let mut journal = ConfigMutationJournal::capture_at(path.clone()).unwrap();
        let retired = disable_ibus_evdev_fallback_at(&mut journal, &path).unwrap();
        assert!(retired.changed && retired.served_terminals);
        // WX-1229B-01: retiring the fallback never turns preedit on by
        // itself; setup does that only after the evdev service stopped.
        let retired_only = Config::load(&path).unwrap().settings;
        assert!(!retired_only.raw_capture_fallback_enabled);
        assert!(!retired_only.ibus_terminal_preedit);
        enable_ibus_terminals_at(&mut journal, &path, false).unwrap();
        let moved = Config::load(&path).unwrap().settings;
        assert!(
            moved.ibus_terminal_preedit,
            "terminals keep working through IBus"
        );
        assert_eq!(moved.terminal_apps, ["org.kde.konsole"]);
        journal.rollback().unwrap();
        let restored = Config::load(&path).unwrap().settings;
        assert!(restored.raw_capture_fallback_enabled);
        assert!(!restored.ibus_terminal_preedit);

        // No terminal list: nothing to keep working, so the setting is left alone.
        write(
            "[settings]\nraw_capture_fallback_enabled = true\nraw_capture_apps = [\"firefox\"]\n",
        );
        let mut journal = ConfigMutationJournal::capture_at(path.clone()).unwrap();
        let retired = disable_ibus_evdev_fallback_at(&mut journal, &path).unwrap();
        assert!(retired.changed && !retired.served_terminals);
        // A retired route without terminals hands IBus none to fill in.
        enable_ibus_terminals_at(&mut journal, &path, false).unwrap();
        assert!(!Config::load(&path).unwrap().settings.ibus_terminal_preedit);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ibus_setup_disables_fallback_in_a_recoverable_config_transaction() {
        use std::os::unix::fs::PermissionsExt;

        let directory = env::temp_dir().join(format!(
            "wayexpand-ibus-fallback-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("expansions.toml");
        fs::write(
            &path,
            "[settings]\nraw_capture_fallback_enabled = true\nraw_capture_apps = [\"firefox\"]\n\n[[expansion]]\ntrigger = \":x\"\nreplacement = \"y\"\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let mut journal = ConfigMutationJournal::capture_at(path.clone()).unwrap();
        assert!(
            disable_ibus_evdev_fallback_at(&mut journal, &path)
                .unwrap()
                .changed
        );
        assert!(
            !Config::load(&path)
                .unwrap()
                .settings
                .raw_capture_fallback_enabled
        );
        journal.rollback().unwrap();
        let restored = Config::load(&path).unwrap();
        assert!(restored.settings.raw_capture_fallback_enabled);
        assert_eq!(restored.settings.raw_capture_apps, ["firefox"]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn removing_scope_drop_in_is_reversible() {
        let directory = env::temp_dir().join(format!(
            "wayexpand-scope-dropin-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("30-terminal-apps-only.conf");
        fs::write(
            &path,
            "[Service]\nEnvironment=WAYEXPAND_TERMINAL_APPS_ONLY=1\n",
        )
        .unwrap();
        let mut journal = PreparedFileJournal::capture(path.clone()).unwrap();
        journal.remove().unwrap();
        assert!(!path.exists());
        journal.restore().unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[Service]\nEnvironment=WAYEXPAND_TERMINAL_APPS_ONLY=1\n"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    fn enabled_service(active: bool, unit_file_state: &str) -> (UserService, UnitState) {
        (
            UserService::Control,
            UnitState {
                installed: true,
                enabled: true,
                unit_file_state: unit_file_state.into(),
                active,
                failed: false,
            },
        )
    }

    #[test]
    fn ibus_service_topology_disables_inactive_enabled_conflicts_but_keeps_its_companion() {
        let inventory = ServiceInventory::from_states(vec![
            (
                UserService::InputMethod,
                UnitState {
                    installed: true,
                    enabled: true,
                    unit_file_state: "enabled".into(),
                    active: false,
                    failed: false,
                },
            ),
            (
                UserService::Evdev,
                UnitState {
                    installed: true,
                    enabled: true,
                    unit_file_state: "enabled-runtime".into(),
                    active: false,
                    failed: false,
                },
            ),
            enabled_service(false, "enabled"),
        ]);

        let control_topology = ibus_services_to_disable(&inventory, CompanionService::Control);
        assert_eq!(
            control_topology
                .iter()
                .map(|(service, _)| *service)
                .collect::<Vec<_>>(),
            [UserService::InputMethod, UserService::Evdev]
        );
        let terminal_topology = ibus_services_to_disable(&inventory, CompanionService::Terminals);
        assert_eq!(
            terminal_topology
                .iter()
                .map(|(service, _)| *service)
                .collect::<Vec<_>>(),
            [UserService::InputMethod, UserService::Control]
        );
    }

    #[test]
    fn disabling_an_inactive_enabled_competitor_clears_both_enablement_scopes() {
        let state = UnitState {
            installed: true,
            enabled: true,
            unit_file_state: "enabled-runtime".into(),
            active: false,
            failed: false,
        };
        let mut calls = Vec::new();
        disable_competing_unit(UserService::InputMethod, &state, |arguments| {
            calls.push(
                arguments
                    .iter()
                    .map(|word| (*word).to_owned())
                    .collect::<Vec<_>>(),
            );
            Ok(true)
        })
        .unwrap();
        assert_eq!(
            calls,
            vec![
                vec!["--user", "disable", "wayexpand-input-method.service"],
                vec![
                    "--user",
                    "disable",
                    "--runtime",
                    "wayexpand-input-method.service"
                ],
            ]
        );
    }

    #[test]
    fn private_staging_manifest_is_removed_when_scope_ends() {
        let path = env::temp_dir().join(format!(
            "wayexpand-staged-manifest-test-{}",
            std::process::id()
        ));
        fs::write(&path, b"<component />").unwrap();
        drop(PrivateStagingFile(Some(path.clone())));
        assert!(!path.exists());
    }

    #[test]
    fn gnome_setup_resume_is_persisted_only_when_a_new_login_is_required() {
        let directory = env::temp_dir().join(format!(
            "wayexpand-gnome-resume-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        let config = directory.join("expansions.toml");
        persist_gnome_setup_resume(false, &config, IbusSetupOptions::default()).unwrap();
        assert!(!wayexpand_core::gnome_ibus_setup_resume_pending_for_session(&config, true, true));
        persist_gnome_setup_resume(true, &config, IbusSetupOptions::default()).unwrap();
        assert!(wayexpand_core::gnome_ibus_setup_resume_pending_for_session(
            &config, true, true
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn plasma_ibus_environment_path_uses_xdg_home_then_home_fallback() {
        assert_eq!(
            plasma_ibus_environment_path_from(
                Some(Path::new("/tmp/custom-config")),
                Some(Path::new("/home/tester")),
            ),
            Some(PathBuf::from(
                "/tmp/custom-config/plasma-workspace/env/wayexpand-ibus.sh"
            )),
        );
        assert_eq!(
            plasma_ibus_environment_path_from(None, Some(Path::new("/home/tester"))),
            Some(PathBuf::from(
                "/home/tester/.config/plasma-workspace/env/wayexpand-ibus.sh"
            )),
        );
        assert_eq!(
            plasma_ibus_environment_path_from(Some(Path::new("relative")), None),
            None,
        );
    }

    #[test]
    fn legacy_plasma_ibus_environment_is_recognized_for_cleanup() {
        let legacy = b"# Written by `wayexpand setup --backend ibus`.\n\
            # Restart GTK/Qt applications after changing this file.\n\
            export GTK_IM_MODULE=ibus\n\
            export QT_IM_MODULE=ibus\n\
            export XMODIFIERS=@im=ibus\n";
        assert!(is_legacy_plasma_ibus_environment(legacy));
    }

    #[test]
    fn legacy_plasma_environment_cleanup_recognizer_keeps_user_scripts() {
        assert!(!is_legacy_plasma_ibus_environment(
            b"# user-managed content\nexport GTK_IM_MODULE=ibus\n"
        ));
        assert!(!is_legacy_plasma_ibus_environment(
            b"# Written by `wayexpand setup --backend ibus`.\n\
              export GTK_IM_MODULE=ibus\n\
              export QT_IM_MODULE=ibus\n\
              export XMODIFIERS=@im=ibus\n\
              echo user-command\n"
        ));
    }

    #[test]
    fn prepared_file_removal_is_revision_checked_and_rollback_restores_original() {
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-prepared-remove-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("legacy.sh");
        fs::write(&path, b"old managed environment\n").unwrap();

        let mut journal = PreparedFileJournal::capture(path.clone()).unwrap();
        assert!(journal.remove().unwrap());
        assert!(!path.exists());
        assert!(journal.restore().unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"old managed environment\n");

        fs::remove_file(path).unwrap();
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ibus_setup_removes_only_its_unchanged_terminal_scope_drop_in() {
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-ibus-scope-remove-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(TERMINAL_DROP_IN);
        fs::write(&path, terminal_scope_drop_in_contents()).unwrap();

        let mut journal = PreparedFileJournal::capture(path.clone()).unwrap();
        assert!(journal
            .remove_if_original_bytes_match(terminal_scope_drop_in_contents())
            .unwrap());
        assert!(!path.exists());
        assert!(journal.restore().unwrap());
        assert_eq!(fs::read(&path).unwrap(), terminal_scope_drop_in_contents());

        fs::write(&path, b"# user changed this file\n[Service]\n").unwrap();
        let mut journal = PreparedFileJournal::capture(path.clone()).unwrap();
        assert!(!journal
            .remove_if_original_bytes_match(terminal_scope_drop_in_contents())
            .unwrap());
        assert!(path.exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn prepared_file_removal_does_not_delete_a_concurrent_replacement() {
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-prepared-remove-conflict-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("legacy.sh");
        fs::write(&path, b"old managed environment\n").unwrap();

        let mut journal = PreparedFileJournal::capture(path.clone()).unwrap();
        fs::write(&path, b"new user environment\n").unwrap();
        assert!(journal.remove().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new user environment\n");

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn compatibility_off_is_reported_as_incomplete_setup() {
        assert!(replacement_authorization_required(
            wayexpand_core::CompatibilityMode::Off
        ));
        assert!(!replacement_authorization_required(
            wayexpand_core::CompatibilityMode::TrackedFocus
        ));
    }

    #[test]
    fn ibus_setup_consent_names_interleaving_and_irreversible_partial_output() {
        let details = IBUS_NON_ATOMIC_CONSENT_DETAILS.join(" ");
        for required_warning in [
            "Typing, focus changes, or backend failure",
            "interleaved or partial text",
            "cannot be rolled back",
            "will not retry an uncertain result",
            "compatibility_mode = \"off\" refuses replacement",
            "Headless tests do not certify physical-session target integrity",
            "no accepted physical-session certification for this route",
        ] {
            assert!(
                details.contains(required_warning),
                "missing IBus setup consent warning: {required_warning}"
            );
        }
    }

    /// Setup runs from a terminal or the settings window. When that window
    /// is a normal IBus field without surrounding text, the field checks
    /// fail, but the route is fine: setup must not roll back for it.
    #[test]
    fn setup_ignores_the_field_it_was_launched_from() {
        let check = |id: &'static str, state| chain::IbusCheck {
            id,
            title: "test",
            state,
            problem_id: None,
            detail: "test".into(),
            fix: None,
            remediation: None,
        };
        let launched_from_terminal = chain::IbusChainReport {
            desktop: chain::IbusDesktop::Gnome,
            checks: vec![
                check("selected", chain::IbusCheckState::Pass),
                check("field-input", chain::IbusCheckState::Pass),
                check("surrounding-text", chain::IbusCheckState::Fail),
                check("target-insertion", chain::IbusCheckState::Fail),
            ],
            activity: None,
        };
        assert!(launched_from_terminal.first_failure().is_some());
        assert!(launched_from_terminal.first_route_failure().is_none());
        assert_eq!(
            setup_route_failure_problem_id(
                &launched_from_terminal,
                &crate::commands::ibus::RouteOverlap::None
            ),
            None
        );
        // A route failure after them is still found.
        let mut broken = launched_from_terminal;
        broken
            .checks
            .push(check("engine-running", chain::IbusCheckState::Fail));
        assert_eq!(broken.first_route_failure().unwrap().id, "engine-running");
    }

    #[test]
    fn setup_route_failures_keep_stable_problem_ids() {
        let report = chain::IbusChainReport {
            desktop: chain::IbusDesktop::KdeWayland,
            checks: vec![chain::IbusCheck {
                id: "desktop",
                title: "KWin sends input to IBus",
                state: chain::IbusCheckState::Fail,
                problem_id: Some("WX-KWIN-IBUS-002"),
                detail: "test".into(),
                fix: None,
                remediation: None,
            }],
            activity: None,
        };
        let no_overlap = crate::commands::ibus::RouteOverlap::None;
        assert_eq!(
            setup_route_failure_problem_id(&report, &no_overlap),
            Some("WX-KWIN-IBUS-002")
        );

        let generic_failure = chain::IbusChainReport {
            desktop: chain::IbusDesktop::KdeWayland,
            checks: vec![chain::IbusCheck {
                id: "desktop",
                title: "KWin sends input to IBus",
                state: chain::IbusCheckState::Fail,
                problem_id: None,
                detail: "test".into(),
                fix: None,
                remediation: None,
            }],
            activity: None,
        };
        assert_eq!(
            setup_route_failure_problem_id(&generic_failure, &no_overlap),
            Some("WX-IBUS-SETUP-001")
        );
        let selected_with_overlap = chain::IbusChainReport {
            desktop: chain::IbusDesktop::KdeWayland,
            checks: vec![chain::IbusCheck {
                id: "selected",
                title: "WayExpand is the active input method",
                state: chain::IbusCheckState::Pass,
                problem_id: None,
                detail: "test".into(),
                fix: None,
                remediation: None,
            }],
            activity: None,
        };
        let everywhere = crate::commands::ibus::RouteOverlap::Everywhere {
            source: "evdev".into(),
        };
        assert_eq!(
            setup_route_failure_problem_id(&selected_with_overlap, &everywhere),
            Some("WX-IBUS-SETUP-002")
        );
        assert_eq!(
            setup_route_failure_problem_id(
                &chain::IbusChainReport {
                    desktop: chain::IbusDesktop::KdeWayland,
                    checks: vec![],
                    activity: None,
                },
                &no_overlap
            ),
            None
        );
    }

    fn healthy_companion_status(source: &str) -> serde_json::Value {
        serde_json::json!({
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "daemon_commit": crate::build_info::COMMIT,
            "daemon_version": crate::build_info::VERSION,
            "source": source,
            "backend": "libei",
            "config_state": "ok",
            "config_generation": 1,
            "config_active_path": default_config_path().display().to_string(),
            "output_connection_state": "connected",
            "output_health": "ok",
            "state": if source == "evdev" { "connected" } else { "running" },
            "route_available": source == "evdev",
            "matching_available": source == "evdev",
            "matching_unavailable_reason": if source == "evdev" { "none" } else { "unknown" },
            "terminal_apps_only": source == "evdev",
            "raw_capture_fallback_enabled": false,
            "raw_capture_app_count": 0,
            "input_connection_state": if source == "evdev" { "connected" } else { "unknown" },
        })
    }

    #[test]
    fn scoped_evdev_is_ready_while_waiting_for_a_configured_application() {
        let mut status = healthy_companion_status("evdev");
        status["matching_available"] = false.into();
        status["matching_unavailable_reason"] = "application_scope_denied".into();
        status["terminal_apps_only"] = true.into();
        assert!(matches!(
            companion_readiness(UserService::Evdev, &status),
            crate::setup_service::RouteReadiness::AwaitingCompatibleApplication { .. }
        ));
        assert_eq!(companion_readiness_error(UserService::Evdev, &status), None);
    }

    #[test]
    fn raw_capture_application_scope_is_accepted_as_a_scoped_companion() {
        let mut status = healthy_companion_status("evdev");
        status["terminal_apps_only"] = false.into();
        status["raw_capture_fallback_enabled"] = true.into();
        status["raw_capture_app_count"] = 2.into();
        assert!(matches!(
            companion_readiness(UserService::Evdev, &status),
            crate::setup_service::RouteReadiness::Ready { .. }
        ));
    }

    #[test]
    fn scoped_evdev_does_not_treat_pause_or_an_unconfigured_scope_as_ready() {
        let mut status = healthy_companion_status("evdev");
        status["matching_available"] = false.into();
        status["matching_unavailable_reason"] = "paused".into();
        status["terminal_apps_only"] = true.into();
        assert!(matches!(
            companion_readiness(UserService::Evdev, &status),
            crate::setup_service::RouteReadiness::ConnectedButBlocked { .. }
        ));

        status["matching_unavailable_reason"] = "application_scope_denied".into();
        status["terminal_apps_only"] = false.into();
        assert!(matches!(
            companion_readiness(UserService::Evdev, &status),
            crate::setup_service::RouteReadiness::ConnectedButBlocked { .. }
        ));
    }

    fn ready_ibus_report(desktop: chain::IbusDesktop) -> chain::IbusChainReport {
        let ids = [
            "tools",
            "component",
            "manifest",
            "manifest-scope",
            "registered",
            "daemon",
            "selected",
            "engine",
            "config-generation",
            "consent",
            "gnome-session",
            "gnome-source-registered",
            "gnome-source-active",
            "desktop",
            "toolkit-environment",
            "desktop-shell-environment",
        ];
        chain::IbusChainReport {
            desktop,
            checks: ids
                .into_iter()
                .map(|id| chain::IbusCheck {
                    id,
                    title: id,
                    state: chain::IbusCheckState::Pass,
                    problem_id: None,
                    detail: "ready".into(),
                    fix: None,
                    remediation: None,
                })
                .collect(),
            activity: Some(wayexpand_backend_ibus::telemetry::IbusStatusReading {
                status: wayexpand_backend_ibus::telemetry::IbusTelemetry::new().snapshot(),
                live: true,
            }),
        }
    }

    #[test]
    fn ibus_readiness_requires_engine_selection_and_healthy_generation_but_not_a_prior_expansion() {
        let mut report = ready_ibus_report(chain::IbusDesktop::Gnome);
        assert_eq!(ibus_engine_readiness_error(&report), None);
        // Field input and an actual application insertion are intentionally
        // absent: onboarding performs those as an explicit user test.
        report
            .checks
            .retain(|check| !matches!(check.id, "field-input" | "target-insertion"));
        assert_eq!(ibus_engine_readiness_error(&report), None);

        report
            .checks
            .iter_mut()
            .find(|check| check.id == "selected")
            .unwrap()
            .state = chain::IbusCheckState::Warn;
        assert!(ibus_engine_readiness_error(&report)
            .unwrap()
            .contains("selected"));
    }

    #[test]
    fn ibus_readiness_requires_the_exact_running_engine_build() {
        let mut report = ready_ibus_report(chain::IbusDesktop::Gnome);
        report.activity.as_mut().unwrap().status.build_version = Some("1.3.7-dev+older".into());
        assert!(ibus_engine_readiness_error(&report)
            .unwrap()
            .contains("different or unidentified WayExpand build"));

        report.activity.as_mut().unwrap().status.build_version = None;
        assert!(ibus_engine_readiness_error(&report)
            .unwrap()
            .contains("different or unidentified WayExpand build"));

        report.activity = None;
        assert!(ibus_engine_readiness_error(&report)
            .unwrap()
            .contains("no live process identity"));
    }

    #[test]
    fn companion_readiness_checks_build_schema_config_backend_and_runtime() {
        let mut status = healthy_companion_status("evdev");
        if crate::doctor::status::daemon_build_unknown(
            Some(crate::build_info::COMMIT),
            Some(crate::build_info::VERSION),
        ) {
            assert!(companion_readiness_error(UserService::Evdev, &status)
                .unwrap()
                .contains("build identity"));
            return;
        }
        assert_eq!(companion_readiness_error(UserService::Evdev, &status), None);

        status["daemon_commit"] = "older-build".into();
        assert!(companion_readiness_error(UserService::Evdev, &status)
            .unwrap()
            .contains("build identity"));
        status = healthy_companion_status("evdev");
        status["status_schema"] = (crate::CONTROL_STATUS_SCHEMA - 1).into();
        assert!(companion_readiness_error(UserService::Evdev, &status)
            .unwrap()
            .contains("schema"));
        status = healthy_companion_status("evdev");
        status["backend"] = "other".into();
        assert!(companion_readiness_error(UserService::Evdev, &status)
            .unwrap()
            .contains("expected libei"));
        status = healthy_companion_status("evdev");
        status["config_generation"] = 0.into();
        assert!(companion_readiness_error(UserService::Evdev, &status)
            .unwrap()
            .contains("configuration"));
        status = healthy_companion_status("evdev");
        status["matching_available"] = false.into();
        assert!(companion_readiness_error(UserService::Evdev, &status)
            .unwrap()
            .contains("matching is unavailable"));
    }

    #[test]
    fn evdev_companion_readiness_accepts_only_the_requested_output_backend() {
        let mut status = healthy_companion_status("evdev");
        status["backend"] = "uinput".into();
        assert_eq!(
            companion_readiness_error_for_backend(UserService::Evdev, &status, "uinput"),
            None
        );
        assert!(companion_readiness_error(UserService::Evdev, &status)
            .unwrap()
            .contains("expected libei"));
    }

    #[test]
    fn control_companion_requires_healthy_output_but_not_text_capture() {
        let status = healthy_companion_status("stdin");
        let error = companion_readiness_error(UserService::Control, &status);
        if crate::doctor::status::daemon_build_unknown(
            Some(crate::build_info::COMMIT),
            Some(crate::build_info::VERSION),
        ) {
            assert!(error.unwrap().contains("build identity"));
        } else {
            assert_eq!(error, None);
        }
    }

    #[test]
    fn gsettings_string_lists_round_trip() {
        assert_eq!(parse_string_list("@as []\n"), Some(Vec::new()));
        assert_eq!(
            parse_string_list("['xkb:us::eng', 'wayexpand']\n"),
            Some(vec!["xkb:us::eng".to_owned(), "wayexpand".to_owned()])
        );
        assert_eq!(parse_string_list("not a list"), None);
        assert_eq!(
            format_string_list(&["xkb:us::eng".into(), "wayexpand".into()]),
            "['xkb:us::eng', 'wayexpand']"
        );
    }

    #[test]
    fn gnome_shell_is_the_only_ibus_engine_selector_on_gnome() {
        assert!(gnome_selects_ibus_engine_through_shell(IbusDesktop::Gnome));
        assert!(!gnome_selects_ibus_engine_through_shell(
            IbusDesktop::KdeWayland
        ));
        assert!(!gnome_selects_ibus_engine_through_shell(
            IbusDesktop::OtherWayland
        ));
    }

    #[test]
    fn gnome_selection_requires_a_live_engine_not_a_stale_global_descriptor() {
        assert!(!ibus_selection_ready(true, true, false));
        assert!(ibus_selection_ready(true, true, true));
        assert!(!ibus_selection_ready(true, false, true));
        assert!(ibus_selection_ready(false, true, false));
    }

    #[test]
    fn installed_manifest_uses_stable_system_engine_for_multiple_users() {
        let alice_manifest = component_manifest();
        let bob_manifest = component_manifest();
        assert_eq!(alice_manifest, bob_manifest);
        assert!(
            alice_manifest.contains(&format!("<exec>{}</exec>", shared_engine_path().display()))
        );
        let alice_exec = manifest_exec(alice_manifest.as_bytes());
        let bob_exec = manifest_exec(bob_manifest.as_bytes());
        assert!(preserve_shared_registration(true, true, true, alice_exec));
        assert!(preserve_shared_registration(true, true, true, bob_exec));
        assert!(!preserve_shared_registration(
            true,
            true,
            true,
            Some("/home/alice/.local/bin/wayexpand-ibus")
        ));
        assert!(!alice_manifest.contains("/home/alice"));
        assert!(!alice_manifest.contains("/home/bob"));
        assert!(alice_manifest.contains("<name>org.freedesktop.IBus.WayExpand</name>"));
    }

    #[test]
    fn shared_ibus_executable_must_be_root_owned_executable_and_not_group_or_world_writable() {
        assert!(trusted_system_executable(true, 0, 0o755));
        assert!(trusted_system_executable(true, 0, 0o750));
        assert!(!trusted_system_executable(true, 1000, 0o755));
        assert!(!trusted_system_executable(false, 0, 0o755));
        assert!(!trusted_system_executable(true, 0, 0o644));
        assert!(!trusted_system_executable(true, 0, 0o775));
        assert!(!trusted_system_executable(true, 0, 0o777));
    }

    #[test]
    fn package_owned_ibus_exec_is_recognized_and_never_migrated_as_a_user_manifest() {
        let contract: toml::Value =
            toml::from_str(include_str!("../../../installer-components.toml")).unwrap();
        let package_exec = contract["components"]["ibus"]["package_install_exec"]
            .as_str()
            .unwrap();
        let package_path = contract["components"]["ibus"]["package_install_exec_path"]
            .as_str()
            .unwrap();
        assert_eq!(
            manifest_exec(COMPONENT_TEMPLATE.as_bytes()),
            Some(package_exec)
        );
        let packaged_xml = format!("<component><exec>{package_exec}</exec></component>");
        let absolute_packaged_xml = format!("<component><exec>{package_path}</exec></component>");
        assert_eq!(manifest_exec(packaged_xml.as_bytes()), Some(package_exec));
        assert!(is_package_manifest_exec(package_exec));
        assert!(is_package_manifest_exec(package_path));
        assert!(!is_package_manifest_exec(
            "/home/alice/.local/bin/wayexpand-ibus"
        ));
        assert_eq!(
            manifest_exec(absolute_packaged_xml.as_bytes()),
            Some(package_path)
        );
        assert!(preserve_package_registration(
            true,
            true,
            true,
            Some(package_exec)
        ));
        assert!(!preserve_package_registration(
            true,
            false,
            true,
            Some(package_exec)
        ));
        assert!(!preserve_package_registration(
            true,
            true,
            false,
            Some(package_exec)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn stale_engine_scan_lists_only_older_wayexpand_ibus_processes() {
        use std::os::unix::fs::symlink;
        use std::time::{SystemTime, UNIX_EPOCH};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "wayexpand-stale-ibus-test-{}-{unique}",
            std::process::id()
        ));
        let proc_root = root.join("proc");
        fs::create_dir_all(&proc_root).unwrap();
        let installed = root.join("current-engine");
        let old = root.join("previous-engine");
        fs::write(&installed, b"current").unwrap();
        fs::write(&old, b"previous").unwrap();
        // The root-owned copy the shared IBus component launches.
        let shared = root.join("shared-engine");
        fs::write(&shared, b"current").unwrap();

        for (pid, executable, comm) in [
            (101, &installed, "wayexpand-ibus"),
            (202, &old, "wayexpand-ibus"),
            (303, &old, "other-process"),
            (404, &old, "ibus-wrapper"),
            (505, &shared, "wayexpand-ibus"),
        ] {
            let process = proc_root.join(pid.to_string());
            fs::create_dir(&process).unwrap();
            fs::write(process.join("comm"), format!("{comm}\n")).unwrap();
            symlink(executable, process.join("exe")).unwrap();
        }
        fs::write(
            proc_root.join("404/cmdline"),
            b"/usr/libexec/wayexpand-ibus\0--ibus\0",
        )
        .unwrap();

        let stale = stale_engine_processes_at(
            &proc_root,
            unsafe { libc::geteuid() },
            &fs::canonicalize(&installed).unwrap(),
            Some(&shared),
        );
        assert_eq!(
            stale,
            vec![
                StaleEngineProcess {
                    pid: 202,
                    executable: old.clone(),
                },
                StaleEngineProcess {
                    pid: 404,
                    executable: old.clone(),
                }
            ]
        );
        // A shared copy from another build is stale like any old engine.
        let stale = stale_engine_processes_at(
            &proc_root,
            unsafe { libc::geteuid() },
            &fs::canonicalize(&installed).unwrap(),
            None,
        );
        assert!(stale.iter().any(|process| process.pid == 505));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn default_terminal_apps_are_valid_terminal_app_ids() {
        assert!(
            DEFAULT_TERMINAL_APPS.contains(&"konsole"),
            "include Konsole's WM_CLASS as well as its desktop-file ID"
        );
        let mut config =
            Config::parse("[[expansion]]\ntrigger = \":x\"\nreplacement = \"y\"\n").unwrap();
        config.settings.terminal_apps = DEFAULT_TERMINAL_APPS
            .iter()
            .map(|app| (*app).to_owned())
            .collect();
        config.validate().unwrap();
    }

    #[test]
    fn failed_setup_rollback_restores_source_presence_and_fleet_settings() {
        use std::os::unix::fs::PermissionsExt;

        let directory = env::temp_dir().join(format!(
            "wayexpand-setup-config-rollback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("expansions.toml");
        fs::write(&path, "[settings]\nallow_clipboard = false\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let mut journal = ConfigMutationJournal::capture_at(path.clone()).unwrap();
        let original = Config::load_versioned(&path).unwrap();
        let before_effective =
            wayexpand_core::FleetConfig::load_standard_with_base_source_and_policy(
                original.config.clone(),
                original.source(),
                &wayexpand_core::OrganizationPolicy::default(),
                wayexpand_core::LibraryLoadMode::Inspect,
            )
            .unwrap()
            .config
            .settings
            .compatibility_mode;
        assert!(!original.source().contains("compatibility_mode"));
        let original_source = original.source().to_owned();

        let mut setup_config = original.config;
        setup_config.settings.compatibility_mode = wayexpand_core::CompatibilityMode::TrackedFocus;
        let written_revision = setup_config
            .save_preserving_source_if_revision_matches(&path, &original.revision)
            .unwrap();
        journal.write_attempted = true;
        journal.note_write(written_revision);

        assert_eq!(
            Config::load_versioned(&path)
                .unwrap()
                .config
                .settings
                .compatibility_mode,
            wayexpand_core::CompatibilityMode::TrackedFocus
        );
        let restored = journal.rollback().unwrap();
        assert!(!restored.is_empty());

        let after = Config::load_versioned(&path).unwrap();
        assert_eq!(after.source(), original_source);
        assert!(!after.source().contains("compatibility_mode"));
        let after_effective =
            wayexpand_core::FleetConfig::load_standard_with_base_source_and_policy(
                after.config.clone(),
                after.source(),
                &wayexpand_core::OrganizationPolicy::default(),
                wayexpand_core::LibraryLoadMode::Inspect,
            )
            .unwrap()
            .config
            .settings
            .compatibility_mode;
        assert_eq!(after_effective, before_effective);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn terminal_setup_enables_handoff_and_preserves_custom_terminal_scope() {
        let mut config = Config::parse(
            r#"[settings]
terminal_apps = ["app_id_exact:com.example.Terminal"]
"#,
        )
        .unwrap();
        assert!(enable_terminal_evdev_handoff(&mut config));
        assert_eq!(
            config.settings.terminal_apps,
            ["app_id_exact:com.example.Terminal"]
        );
        assert!(config.settings.raw_capture_fallback_enabled);
        assert_eq!(
            config.settings.terminal_paste,
            wayexpand_core::TerminalPaste::Multiline
        );
        config.validate().unwrap();

        assert!(!enable_terminal_evdev_handoff(&mut config));
    }

    #[test]
    fn setup_enables_clipboard_paste_only_on_the_first_handoff() {
        use wayexpand_core::TerminalPaste;
        // An explicit mode is never replaced.
        let mut always = Config::parse("[settings]\nterminal_paste = \"always\"\n").unwrap();
        assert!(enable_terminal_evdev_handoff(&mut always));
        assert_eq!(always.settings.terminal_paste, TerminalPaste::Always);

        // Once the handoff exists, re-running setup keeps a later "off".
        let mut configured = Config::parse(
            "[settings]\nraw_capture_fallback_enabled = true\nterminal_apps = [\"kitty\"]\n",
        )
        .unwrap();
        assert!(!enable_terminal_evdev_handoff(&mut configured));
        assert_eq!(configured.settings.terminal_paste, TerminalPaste::Off);
        let _ = apply_evdev_browser_defaults(&mut configured);
        assert_eq!(configured.settings.terminal_paste, TerminalPaste::Off);

        // The browser fallback enables it when it creates the handoff.
        let mut fresh =
            Config::parse("[[expansion]]\ntrigger = \":x\"\nreplacement = \"y\"\n").unwrap();
        let _ = apply_evdev_browser_defaults(&mut fresh);
        assert_eq!(fresh.settings.terminal_paste, TerminalPaste::Multiline);
        fresh.validate().unwrap();
    }

    #[test]
    fn evdev_start_requires_a_current_published_ibus_generation() {
        let observed = |pid, live, generation, requested_generation, mismatches, reload_failed| {
            IbusHandoffObservation {
                pid,
                live,
                diagnostics_available: true,
                generation,
                requested_generation,
                mismatches,
                reload_failed,
            }
        };
        let before = Some(IbusGenerationMarker {
            pid: 40,
            generation: 7,
        });
        assert!(!ibus_handoff_generation_is_ready(
            before,
            true,
            observed(40, true, 7, 7, 0, false)
        ));
        assert!(ibus_handoff_generation_is_ready(
            before,
            true,
            observed(40, true, 8, 8, 0, false)
        ));
        assert!(ibus_handoff_generation_is_ready(
            before,
            true,
            observed(41, true, 1, 1, 0, false)
        ));
        assert!(!ibus_handoff_generation_is_ready(
            before,
            true,
            observed(40, true, 8, 8, 1, false)
        ));
        assert!(!ibus_handoff_generation_is_ready(
            before,
            true,
            observed(40, true, 8, 8, 0, true)
        ));
        assert!(!ibus_handoff_generation_is_ready(
            before,
            true,
            observed(40, false, 8, 8, 0, false)
        ));
        assert!(ibus_handoff_generation_is_ready(
            before,
            false,
            observed(40, true, 7, 7, 0, false)
        ));
        assert!(!ibus_handoff_generation_is_ready(
            before,
            false,
            observed(40, true, 7, 8, 0, false)
        ));
    }

    #[test]
    fn default_browser_apps_are_valid_and_exact_app_ids() {
        let mut config = Config::parse(
            r#"[[expansion]]
trigger = ":x"
replacement = "y"
"#,
        )
        .unwrap();
        config.settings.raw_capture_apps = DEFAULT_BROWSER_APPS
            .iter()
            .map(|app| (*app).to_owned())
            .collect();
        config.validate().unwrap();
        assert!(config
            .settings
            .raw_capture_apps
            .iter()
            .all(|app| app.starts_with("app_id_exact:")));
    }

    #[test]
    fn evdev_browser_setup_seeds_only_an_empty_scope_and_preserves_custom_apps() {
        let mut empty =
            Config::parse("[[expansion]]\ntrigger = \":x\"\nreplacement = \"y\"\n").unwrap();
        let (changed, seeded) = apply_evdev_browser_defaults(&mut empty);
        assert!(changed && seeded);
        assert!(empty.settings.raw_capture_fallback_enabled);
        assert_eq!(
            empty.settings.raw_capture_apps.len(),
            DEFAULT_BROWSER_APPS.len()
        );

        let custom_apps = vec!["app_id_exact:com.example.custom-browser".to_owned()];
        let mut custom = empty.clone();
        custom.settings.raw_capture_apps.clone_from(&custom_apps);
        custom.settings.raw_capture_fallback_enabled = false;
        let (changed, seeded) = apply_evdev_browser_defaults(&mut custom);
        assert!(changed);
        assert!(!seeded);
        assert_eq!(custom.settings.raw_capture_apps, custom_apps);

        let (changed, seeded) = apply_evdev_browser_defaults(&mut custom);
        assert!(!changed && !seeded);
    }

    #[test]
    fn rollback_restores_service_enablement_and_activity_independently() {
        let inventory = ServiceInventory::from_states(vec![
            (
                UserService::Evdev,
                UnitState {
                    installed: true,
                    enabled: false,
                    unit_file_state: "disabled".into(),
                    active: true,
                    failed: false,
                },
            ),
            (
                UserService::Control,
                UnitState {
                    installed: true,
                    enabled: true,
                    unit_file_state: "enabled-runtime".into(),
                    active: false,
                    failed: false,
                },
            ),
        ]);
        let snapshot = SessionSnapshot {
            ibus_daemon_was_running: true,
            global_engine: Some("xkb:us::eng".into()),
            preload_engines: Some("['xkb:us::eng']".into()),
            preload_engines_after: Some("['xkb:us::eng', 'wayexpand']".into()),
            kwin_input_method: Some(Some("old-input-method.so".into())),
            gnome_input_sources: None,
            gnome_input_sources_original: None,
            services: UserService::ALL
                .into_iter()
                .map(|service| OriginalServiceState::capture(service, inventory.state(service)))
                .collect(),
        };
        let mut actions = Vec::<(String, Vec<String>)>::new();
        let failures = snapshot.rollback_with(
            Some("kwriteconfig6"),
            |program, arguments| {
                actions.push((
                    program.to_owned(),
                    arguments
                        .iter()
                        .map(|argument| (*argument).to_owned())
                        .collect(),
                ));
                true
            },
            |program, arguments| {
                if program == "ibus" && arguments == ["engine"] {
                    Some("xkb:us::eng".to_owned())
                } else if program == "gsettings"
                    && arguments.first() == Some(&"get")
                    && arguments.get(2) == Some(&"preload-engines")
                {
                    Some("['xkb:us::eng', 'wayexpand']".to_owned())
                } else {
                    None
                }
            },
        );
        assert!(failures.is_empty(), "rollback failures: {failures:?}");
        // WX-1229B-01: the IBus route is deactivated before any service is
        // restarted.

        assert_eq!(
            &actions[3..],
            [
                (
                    "systemctl".into(),
                    vec!["--user", "disable", "wayexpand-evdev.service"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                ),
                (
                    "systemctl".into(),
                    vec!["--user", "disable", "--runtime", "wayexpand-evdev.service"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                ),
                (
                    "systemctl".into(),
                    vec!["--user", "start", "wayexpand-evdev.service"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                ),
                (
                    "systemctl".into(),
                    vec!["--user", "disable", "wayexpand-control.service"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                ),
                (
                    "systemctl".into(),
                    vec!["--user", "enable", "--runtime", "wayexpand-control.service"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                ),
                (
                    "systemctl".into(),
                    vec!["--user", "stop", "wayexpand-control.service"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                ),
            ]
        );
        assert_eq!(
            &actions[..3],
            [
                (
                    "kwriteconfig6".into(),
                    KWIN_INPUT_METHOD_KEY
                        .into_iter()
                        .chain(["old-input-method.so"])
                        .map(str::to_owned)
                        .collect(),
                ),
                (
                    "gsettings".into(),
                    vec![
                        "set",
                        "org.freedesktop.ibus.general",
                        "preload-engines",
                        "['xkb:us::eng']",
                    ]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                ),
                (
                    "ibus".into(),
                    vec!["engine", "xkb:us::eng"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                ),
            ]
        );
    }

    /// WX-1229B-01: when the previous input method cannot be selected again,
    /// the IBus route may still own fields, so a stopped capture service is
    /// left stopped (and reported) instead of becoming a second owner; a
    /// service that captures nothing is still restored.
    #[test]
    fn rollback_does_not_restart_capture_while_the_ibus_route_is_live() {
        let inventory = ServiceInventory::from_states(vec![
            (
                UserService::Evdev,
                UnitState {
                    installed: true,
                    enabled: true,
                    unit_file_state: "enabled".into(),
                    active: true,
                    failed: false,
                },
            ),
            (
                UserService::Control,
                UnitState {
                    installed: true,
                    enabled: true,
                    unit_file_state: "enabled".into(),
                    active: true,
                    failed: false,
                },
            ),
        ]);
        let snapshot = SessionSnapshot {
            ibus_daemon_was_running: true,
            global_engine: Some("xkb:us::eng".into()),
            services: UserService::ALL
                .into_iter()
                .map(|service| OriginalServiceState::capture(service, inventory.state(service)))
                .collect(),
            ..SessionSnapshot::default()
        };
        let mut actions = Vec::<String>::new();
        let failures = snapshot.rollback_with(
            None,
            |program, arguments| {
                actions.push(format!("{program} {}", arguments.join(" ")));
                // Selecting the previous engine fails.
                program != "ibus"
            },
            |program, arguments| {
                (program == "ibus" && arguments == ["engine"]).then(|| "wayexpand".to_owned())
            },
        );
        assert!(
            failures
                .iter()
                .any(|failure| failure == "IBus selected engine"),
            "{failures:?}"
        );
        assert!(
            failures
                .iter()
                .any(|failure| failure.contains("wayexpand-evdev.service was left stopped")),
            "{failures:?}"
        );
        assert!(
            !actions
                .iter()
                .any(|action| action.contains("wayexpand-evdev.service")),
            "{actions:?}"
        );
        assert!(actions
            .iter()
            .any(|action| action == "systemctl --user start wayexpand-control.service"));
    }
}
