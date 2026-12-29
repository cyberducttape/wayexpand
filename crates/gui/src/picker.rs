//! Quick Picker: `wayexpand-gui --picker`.
//!
//! Search and choose a saved text snippet. The picker delegates insertion to
//! the daemon only when it can verify the original target and the route
//! supports atomic replacement; the daemon applies its normal policy and
//! sensitive-field checks. Otherwise, the picker offers copy-and-paste when
//! organization policy permits it. In that mode app-restricted snippets are
//! hidden because the destination application cannot be verified, and the
//! picker stays open to retain Wayland clipboard ownership until the user
//! pastes and closes it.

use std::{
    collections::{HashMap, HashSet},
    fs,
    hash::{Hash, Hasher},
    io::{Read, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use eframe::egui::{self, Color32, RichText, TextEdit};
use wayexpand_core::{
    classify_clipboard_content, clipboard_action_allowed, form_fields, render_template_preview,
    render_template_with_cursor, template_variables, ClipboardAction, ClipboardContentClass,
    Config, ConfigRevision, ExpansionConfig, ExpansionDelivery, FormField, FormFieldKind,
    FormValues, SnippetLibrary, TemplateContext, TemplateDependencyMetadata,
};

use crate::{
    colorpack::ColorPack,
    lang::{Language, Strings},
    picker_search::score_normalized,
    theme::{self, Palette},
};

/// Bound the authoritative focus-return wait. We never insert into an
/// unverified window after this deadline.
const FOCUS_RETURN_TIMEOUT: Duration = Duration::from_secs(2);
const FOCUS_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How long the picker waits for the daemon to confirm a scheduled insert.
/// Simulated-key backends type long snippets slowly, so this is generous.
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(15);
const DELIVERY_POLL_INTERVAL: Duration = Duration::from_millis(30);
const PREVIEW_CONTEXT_REFRESH: Duration = Duration::from_secs(1);
const MAX_RESULTS: usize = 60;
/// Sinks an unusable snippet below every usable match.
const UNAVAILABLE_PENALTY: i64 = 1_000_000;
const PICKER_SOCKET_NAME: &str = "wayexpand-picker.sock";
const PICKER_SOCKET_READ_TIMEOUT: Duration = Duration::from_millis(250);
const PICKER_FOCUS_CONFIRM_TIMEOUT: Duration = Duration::from_secs(2);
const PICKER_FOCUS_ACK_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_PICKER_FOCUS_CLIENTS: usize = 16;
const PICKER_FOCUS_ACK: u8 = 0x06;
const PICKER_FOCUS_REJECTED: u8 = 0x15;
const PICKER_REQUEST_REJECTED: u8 = 0x17;
const PICKER_READY: u8 = 0x18;
const PICKER_NOT_READY: u8 = 0x19;
/// The live picker accepted the request and asked the compositor for focus,
/// but focus was not confirmed in time. Wayland compositors may refuse focus
/// without an activation token, so this still means "a picker is open"; the
/// second launch must exit instead of reporting an error or starting another.
const PICKER_FOCUS_UNCONFIRMED: u8 = 0x16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ExistingPickerFocus {
    Confirmed,
    Unconfirmed,
}

/// Owns the one picker instance for this login session. Its lifetime also
/// anchors Wayland clipboard ownership; closing the picker releases both.
struct PickerInstance {
    focus_requests: Receiver<PickerRequest>,
    focus_request_state: Arc<Mutex<FocusRequestState>>,
    repaint_context: Arc<Mutex<Option<egui::Context>>>,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    socket: PickerSocket,
}

#[derive(Default)]
struct FocusRequestState {
    pending: bool,
    copy_only: bool,
    acknowledgements: Vec<SyncSender<Option<bool>>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PickerRequest {
    #[default]
    Focus,
    CopyOnly,
    Ready,
}

struct PickerSocket {
    path: PathBuf,
    socket_device: u64,
    socket_inode: u64,
}

impl Drop for PickerSocket {
    fn drop(&mut self) {
        // Do not unlink a replacement socket if the path changed while this
        // picker was starting or running.
        if fs::symlink_metadata(&self.path).is_ok_and(|metadata| {
            metadata.dev() == self.socket_device && metadata.ino() == self.socket_inode
        }) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl PickerInstance {
    /// Returns `None` after asking an existing picker to focus itself.
    fn acquire(copy_only: bool) -> anyhow::Result<Option<Self>> {
        let runtime_dir = picker_runtime_dir()?;
        Self::acquire_at(&runtime_dir.join(PICKER_SOCKET_NAME), copy_only)
    }

    fn acquire_at(socket_path: &Path, copy_only: bool) -> anyhow::Result<Option<Self>> {
        validate_private_runtime_dir(
            socket_path
                .parent()
                .ok_or_else(|| anyhow::anyhow!("picker socket has no parent directory"))?,
        )?;

        for _ in 0..2 {
            if request_existing_picker(socket_path, copy_only)? {
                return Ok(None);
            }

            let listener = match UnixListener::bind(socket_path) {
                Ok(listener) => listener,
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => continue,
                Err(error) => return Err(error.into()),
            };
            let metadata = match fs::symlink_metadata(socket_path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    drop(listener);
                    let _ = fs::remove_file(socket_path);
                    return Err(error.into());
                }
            };
            let socket = PickerSocket {
                path: socket_path.to_owned(),
                socket_device: metadata.dev(),
                socket_inode: metadata.ino(),
            };
            fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))?;
            let metadata = fs::symlink_metadata(socket_path)?;
            if !metadata.file_type().is_socket()
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.permissions().mode() & 0o077 != 0
            {
                anyhow::bail!("picker socket was replaced during startup");
            }

            // There is only one action: bring this window forward. Keep at
            // most one pending request and acknowledge later duplicates as
            // coalesced rather than dropping them when a queue fills.
            let (sender, focus_requests) = mpsc::sync_channel(1);
            let focus_request_state = Arc::new(Mutex::new(FocusRequestState::default()));
            let stop = Arc::new(AtomicBool::new(false));
            let ready = Arc::new(AtomicBool::new(false));
            let worker_stop = Arc::clone(&stop);
            let worker_ready = Arc::clone(&ready);
            let repaint_context = Arc::new(Mutex::new(None));
            let worker_context = Arc::clone(&repaint_context);
            let worker_focus_request_state = Arc::clone(&focus_request_state);
            let worker = thread::Builder::new()
                .name("wayexpand-picker-singleton".into())
                .spawn(move || {
                    serve_picker_requests(
                        listener,
                        sender,
                        worker_stop,
                        worker_ready,
                        worker_context,
                        worker_focus_request_state,
                    )
                })?;
            return Ok(Some(Self {
                focus_requests,
                focus_request_state,
                repaint_context,
                stop,
                ready,
                worker: Some(worker),
                socket,
            }));
        }

        // A competing launch won the bind race. Ask it to focus and exit.
        request_existing_picker(socket_path, copy_only).map(|_| None)
    }

    fn take_focus_request(&self) -> Option<(PickerRequest, Vec<SyncSender<Option<bool>>>)> {
        let mut request = self.focus_requests.try_recv().ok()?;
        while let Ok(next) = self.focus_requests.try_recv() {
            if next == PickerRequest::CopyOnly {
                request = PickerRequest::CopyOnly;
            }
        }
        let Ok(mut state) = self.focus_request_state.lock() else {
            return None;
        };
        if !state.pending {
            return None;
        }
        if state.copy_only {
            request = PickerRequest::CopyOnly;
        }
        state.pending = false;
        state.copy_only = false;
        Some((request, std::mem::take(&mut state.acknowledgements)))
    }

    fn set_repaint_context(&self, context: egui::Context) {
        if let Ok(mut slot) = self.repaint_context.lock() {
            *slot = Some(context);
        }
    }
}

impl Drop for PickerInstance {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // The listener blocks in accept() while idle. A local connection wakes
        // it so teardown joins the worker without a polling loop.
        let _ = UnixStream::connect(&self.socket.path);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn serve_picker_requests(
    listener: UnixListener,
    sender: SyncSender<PickerRequest>,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    repaint_context: Arc<Mutex<Option<egui::Context>>>,
    focus_request_state: Arc<Mutex<FocusRequestState>>,
) {
    let mut clients: Vec<thread::JoinHandle<()>> = Vec::new();
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                let mut active = Vec::with_capacity(clients.len());
                for client in clients.drain(..) {
                    if client.is_finished() {
                        let _ = client.join();
                    } else {
                        active.push(client);
                    }
                }
                clients = active;
                if clients.len() >= MAX_PICKER_FOCUS_CLIENTS {
                    let mut stream = stream;
                    let _ = stream.set_read_timeout(Some(PICKER_SOCKET_READ_TIMEOUT));
                    if read_focus_request(&mut stream).is_some() {
                        let _ = stream.write_all(&[PICKER_FOCUS_REJECTED]);
                    }
                    continue;
                }
                let client_sender = sender.clone();
                let client_stop = Arc::clone(&stop);
                let client_ready = Arc::clone(&ready);
                let client_context = Arc::clone(&repaint_context);
                let client_request_state = Arc::clone(&focus_request_state);
                if let Ok(client) = thread::Builder::new()
                    .name("wayexpand-picker-focus-client".into())
                    .spawn(move || {
                        serve_focus_request(
                            stream,
                            client_sender,
                            client_stop,
                            client_ready,
                            client_context,
                            client_request_state,
                        )
                    })
                {
                    clients.push(client);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    for client in clients {
        let _ = client.join();
    }
}

fn serve_focus_request(
    mut stream: UnixStream,
    sender: SyncSender<PickerRequest>,
    stop: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    repaint_context: Arc<Mutex<Option<egui::Context>>>,
    focus_request_state: Arc<Mutex<FocusRequestState>>,
) {
    let _ = stream.set_read_timeout(Some(PICKER_SOCKET_READ_TIMEOUT));
    let (acknowledgement, acknowledged) = mpsc::sync_channel(1);
    let request = read_focus_request(&mut stream);
    if request == Some(PickerRequest::Ready) {
        let response = if ready.load(Ordering::Acquire) {
            PICKER_READY
        } else {
            PICKER_NOT_READY
        };
        let _ = stream.write_all(&[response]);
        return;
    }
    let accepted = !stop.load(Ordering::Acquire)
        && request.is_some_and(|request| {
            queue_focus_request(&sender, &focus_request_state, request, acknowledgement)
        });
    if accepted {
        if let Ok(context) = repaint_context.lock() {
            if let Some(context) = context.as_ref() {
                context.request_repaint();
            }
        }
    }
    let response = if !accepted {
        PICKER_FOCUS_REJECTED
    } else {
        match acknowledged.recv_timeout(PICKER_FOCUS_ACK_TIMEOUT) {
            Ok(Some(true)) => PICKER_FOCUS_ACK,
            Ok(None) => PICKER_REQUEST_REJECTED,
            // Focus was requested but not granted, or the UI was slow to
            // report it; the picker is still running either way.
            Ok(Some(false)) | Err(mpsc::RecvTimeoutError::Timeout) => PICKER_FOCUS_UNCONFIRMED,
            // The picker dropped the request while closing.
            Err(mpsc::RecvTimeoutError::Disconnected) => PICKER_FOCUS_REJECTED,
        }
    };
    let _ = stream.write_all(&[response]);
}

fn queue_focus_request(
    sender: &SyncSender<PickerRequest>,
    state: &Arc<Mutex<FocusRequestState>>,
    request: PickerRequest,
    acknowledgement: SyncSender<Option<bool>>,
) -> bool {
    let Ok(mut state) = state.lock() else {
        return false;
    };
    state.acknowledgements.push(acknowledgement);
    state.copy_only |= request == PickerRequest::CopyOnly;
    if state.pending {
        return true;
    }
    let request = if state.copy_only {
        PickerRequest::CopyOnly
    } else {
        PickerRequest::Focus
    };
    match sender.try_send(request) {
        Ok(()) | Err(mpsc::TrySendError::Full(_)) => {
            state.pending = true;
            true
        }
        Err(mpsc::TrySendError::Disconnected(_)) => {
            state.acknowledgements.pop();
            false
        }
    }
}

/// Unix stream reads may return only part of an application-level request.
/// Each connection carries exactly one fixed-size command.
fn read_focus_request(stream: &mut UnixStream) -> Option<PickerRequest> {
    let mut request = [0u8; b"focus".len()];
    stream.read_exact(&mut request).ok()?;
    match &request {
        b"focus" => Some(PickerRequest::Focus),
        b"copy!" => Some(PickerRequest::CopyOnly),
        b"ready" => Some(PickerRequest::Ready),
        _ => None,
    }
}

fn picker_runtime_dir() -> anyhow::Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    if let Some(path) = std::env::var_os("XDG_RUNTIME_DIR") {
        let path = PathBuf::from(path);
        validate_private_runtime_dir(&path)?;
        return Ok(path);
    }

    // Some launchers omit XDG_RUNTIME_DIR. Create a per-UID private fallback
    // under the system temporary directory rather than using a shared socket
    // pathname directly in /tmp.
    let path = std::env::temp_dir().join(format!("wayexpand-runtime-{uid}"));
    if !path.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700).create(&path)?;
    }
    validate_private_runtime_dir(&path)?;
    Ok(path)
}

fn validate_private_runtime_dir(path: &Path) -> anyhow::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.permissions().mode() & 0o700 != 0o700
    {
        anyhow::bail!("picker runtime directory must be a private directory owned by this user");
    }
    Ok(())
}

fn remove_stale_picker_socket(path: &Path) -> anyhow::Result<()> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() } {
        anyhow::bail!("refusing to replace an unexpected file at the picker socket path");
    }
    fs::remove_file(path)?;
    Ok(())
}

fn request_existing_picker(socket_path: &Path, copy_only: bool) -> anyhow::Result<bool> {
    Ok(request_existing_picker_focus(socket_path, copy_only)?.is_some())
}

fn request_existing_picker_focus(
    socket_path: &Path,
    copy_only: bool,
) -> anyhow::Result<Option<ExistingPickerFocus>> {
    match UnixStream::connect(socket_path) {
        Ok(mut stream) => {
            stream.set_write_timeout(Some(PICKER_SOCKET_READ_TIMEOUT))?;
            stream.set_read_timeout(Some(PICKER_FOCUS_ACK_TIMEOUT + Duration::from_secs(1)))?;
            stream.write_all(if copy_only { b"copy!" } else { b"focus" })?;
            let mut response = [0u8; 1];
            stream.read_exact(&mut response)?;
            match response[0] {
                PICKER_FOCUS_ACK => Ok(Some(ExistingPickerFocus::Confirmed)),
                PICKER_FOCUS_UNCONFIRMED => Ok(Some(ExistingPickerFocus::Unconfirmed)),
                PICKER_FOCUS_REJECTED => {
                    anyhow::bail!(
                        "the existing picker is shutting down and could not accept the focus request; try opening it again"
                    )
                }
                PICKER_REQUEST_REJECTED => {
                    if copy_only {
                        anyhow::bail!(
                            "the existing picker could not refresh its configuration or policy, or clipboard copying is disabled by policy"
                        )
                    } else {
                        anyhow::bail!(
                            "the existing picker could not refresh its configuration or policy"
                        )
                    }
                }
                _ => anyhow::bail!("the existing picker returned an invalid focus acknowledgment"),
            }
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            remove_stale_picker_socket(socket_path)?;
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// Ask a live picker to permanently disable direct insertion for this session.
pub(crate) fn focus_existing_picker_copy_only() -> anyhow::Result<Option<ExistingPickerFocus>> {
    let runtime_dir = picker_runtime_dir()?;
    let socket_path = runtime_dir.join(PICKER_SOCKET_NAME);
    validate_private_runtime_dir(&runtime_dir)?;
    request_existing_picker_focus(&socket_path, true)
}

/// Return whether the singleton picker has completed GUI and configuration
/// initialization. A false result means it is not listening yet or has not
/// reached the initialized state.
pub(crate) fn existing_picker_is_ready() -> anyhow::Result<bool> {
    let runtime_dir = picker_runtime_dir()?;
    let socket_path = runtime_dir.join(PICKER_SOCKET_NAME);
    picker_is_ready_at(&socket_path)
}

fn picker_is_ready_at(socket_path: &Path) -> anyhow::Result<bool> {
    let Ok(mut stream) = UnixStream::connect(socket_path) else {
        return Ok(false);
    };
    stream.set_write_timeout(Some(PICKER_SOCKET_READ_TIMEOUT))?;
    stream.set_read_timeout(Some(PICKER_SOCKET_READ_TIMEOUT))?;
    stream.write_all(b"ready")?;
    let mut response = [0u8; 1];
    stream.read_exact(&mut response)?;
    match response[0] {
        PICKER_READY => Ok(true),
        PICKER_NOT_READY => Ok(false),
        _ => anyhow::bail!("the Quick Picker returned an invalid startup response"),
    }
}

/// Launch the copy-only picker and wait briefly for its GUI to initialize so
/// first-run setup never records a picker that immediately failed to start.
pub(crate) fn launch_copy_only_picker(executable: &Path, config_path: &Path) -> anyhow::Result<()> {
    let mut child = std::process::Command::new(executable)
        .arg("--picker")
        .arg("--copy-only")
        .arg(config_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if existing_picker_is_ready()? {
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            anyhow::bail!("Quick Picker exited before it finished opening ({status})");
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Quick Picker did not finish opening within ten seconds");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Rank `entry` against `query` (both compared case-insensitively). A
/// trigger match beats a description match, an earlier match beats a later
/// one, and letters that merely appear in order ("sg" for ";sig") still
/// match, below any substring. `None` means the entry is hidden.
#[cfg(test)]
fn score(query: &str, trigger: &str, description: &str) -> Option<i64> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Some(0);
    }
    let trigger = trigger.to_lowercase();
    let description = description.to_lowercase();
    score_normalized(&query, &trigger, &description)
}

#[derive(Debug, Clone)]
struct SearchEntry {
    trigger: String,
    description: String,
    app_scope: String,
    availability: Availability,
    clipboard_class: ClipboardContentClass,
}

#[derive(Debug, Clone, Copy, Default)]
struct PreviewDependencies {
    utc_day: bool,
    local_day: bool,
    second: bool,
    host_context: bool,
    uncached: bool,
    max_include_depth: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct PreviewKey {
    utc_day: Option<u64>,
    local_day: Option<String>,
    second: Option<u64>,
    username: Option<u64>,
    hostname: Option<u64>,
}

#[derive(Debug, Clone)]
struct CachedPreview {
    key: PreviewKey,
    text: String,
}

/// Whether the picker can insert or copy a snippet, and if not, why. A
/// snippet the picker cannot use is listed with its reason rather than
/// silently missing; only snippets the user turned off are left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Availability {
    Available,
    /// Disabled by the user.
    Hidden,
    /// Command-backed snippets run only when their trigger is typed.
    RunsCommand,
    /// Form fields need values before the picker can render a copy preview.
    NeedsInput,
    /// A template could not be parsed or rendered safely.
    InvalidTemplate,
    /// Form templates are copy-only and organization policy forbids copying.
    PolicyRestricted,
    /// Copy-only mode cannot check which app receives the paste.
    AppRestricted,
    /// Copy-only mode would put clipboard or secret content on the clipboard.
    ReadsClipboard,
}

#[cfg(test)]
fn picker_availability(expansion: &ExpansionConfig, safe_direct_insert: bool) -> Availability {
    picker_availability_with_policy(expansion, safe_direct_insert, true)
}

#[cfg(test)]
fn picker_availability_with_policy(
    expansion: &ExpansionConfig,
    safe_direct_insert: bool,
    clipboard_fallback_allowed: bool,
) -> Availability {
    let class = classify_clipboard_content(
        &expansion.replacement,
        &SnippetLibrary::default(),
        expansion.command.is_some(),
    );
    picker_availability_with_class(
        expansion,
        safe_direct_insert,
        clipboard_fallback_allowed,
        class,
    )
}

fn picker_availability_with_class(
    expansion: &ExpansionConfig,
    safe_direct_insert: bool,
    clipboard_fallback_allowed: bool,
    clipboard_class: ClipboardContentClass,
) -> Availability {
    if !expansion.enabled {
        Availability::Hidden
    } else if !safe_direct_insert && !expansion.app_filter.is_empty() {
        // Copy-only mode cannot prove which application will receive a
        // manual paste. Keep scoped entries hidden, including commands.
        Availability::AppRestricted
    } else if expansion.command.is_some() {
        Availability::RunsCommand
    } else {
        let fields = match form_fields(&expansion.replacement) {
            Ok(fields) => fields,
            Err(_) => return Availability::InvalidTemplate,
        };
        if !fields.is_empty() {
            // Form entries in the picker render to the clipboard. Do not
            // treat exact focus as permission to copy, nor infer that an
            // app-scoped template is safe for an unverified manual paste.
            if !expansion.app_filter.is_empty() {
                Availability::AppRestricted
            } else if !clipboard_class.is_safe_for_manual_export() {
                Availability::ReadsClipboard
            } else if !clipboard_fallback_allowed {
                Availability::PolicyRestricted
            } else {
                Availability::NeedsInput
            }
        } else if expansion.delivery == ExpansionDelivery::GenerateOnly
            && !clipboard_fallback_allowed
        {
            Availability::PolicyRestricted
        } else if expansion.delivery == ExpansionDelivery::GenerateOnly
            && !expansion.app_filter.is_empty()
        {
            Availability::AppRestricted
        } else if expansion.delivery == ExpansionDelivery::GenerateOnly
            && !clipboard_class.is_safe_for_manual_export()
        {
            Availability::ReadsClipboard
        } else if !safe_direct_insert && !expansion.app_filter.is_empty() {
            Availability::AppRestricted
        } else if !safe_direct_insert && !clipboard_class.is_safe_for_manual_export() {
            Availability::ReadsClipboard
        } else {
            Availability::Available
        }
    }
}

/// Whether the copy-only picker can produce text for the user's clipboard.
/// Keep launcher affordances consistent with the picker; command review alone
/// is not a usable copy-and-paste fallback.
pub(crate) fn copy_only_picker_available(config: &Config, clipboard_allowed: bool) -> bool {
    clipboard_allowed
        && config.expansion.iter().any(|expansion| {
            if !expansion.enabled {
                return false;
            }
            // Copy-only mode cannot verify which application will receive
            // the pasted text, so scoped entries are unavailable even when
            // their output comes from a command.
            if !expansion.app_filter.is_empty() {
                return false;
            }
            // Command entries open a review screen; they do not copy text,
            // so they cannot make the copy-and-paste fallback usable alone.
            if expansion.command.is_some() {
                return false;
            }
            // These common cases do not need template parsing. Apart from
            // avoiding work for every frame of the first-run guide, this
            // keeps large all-disabled or app-scoped libraries cheap to
            // check when no candidate is selectable.
            if !expansion.replacement.contains("{{") && !expansion.replacement.contains("}}") {
                return true;
            }
            SearchEntry::from_expansion_with_policy(expansion, false, clipboard_allowed)
                .selectable()
        })
}

fn picker_form(expansion: &ExpansionConfig) -> Result<PickerForm, String> {
    let fields = form_fields(&expansion.replacement)
        .map_err(|error| format!("Could not read template fields: {error}"))?;
    if fields.is_empty() {
        return Err("This template does not contain fields to fill in.".into());
    }
    let today = fields
        .iter()
        .any(|field| matches!(&field.kind, FormFieldKind::Date { default } if default == "today"))
        .then(wayexpand_core::today_local_date)
        .transpose()
        .map_err(|error| error.to_string())?;
    let mut values = FormValues::default();
    for field in &fields {
        let default = match &field.kind {
            FormFieldKind::Text { default } => default.clone(),
            FormFieldKind::Choice { options, default } => default
                .clone()
                .or_else(|| options.first().cloned())
                .unwrap_or_default(),
            FormFieldKind::Date { default } if default == "today" => {
                today.clone().unwrap_or_default()
            }
            FormFieldKind::Date { default } => default.clone(),
        };
        values.insert(field.key.clone(), default);
    }
    Ok(PickerForm {
        expansion_id: expansion.id.clone(),
        fields,
        values,
    })
}

fn render_picker_form(config: &Config, form: &PickerForm) -> Result<String, String> {
    for field in &form.fields {
        let value = form
            .values
            .get(&field.key)
            .map(String::as_str)
            .unwrap_or_default();
        field
            .validate_value(value)
            .map_err(|error| format!("{}: {error}", field.label))?;
    }
    let expansion = config
        .expansion
        .iter()
        .find(|expansion| expansion.id == form.expansion_id)
        .ok_or_else(|| "This template is no longer in the snippet library.".to_owned())?;
    let mut context = config.template_context(None);
    context.fields = Arc::new(form.values.clone());
    render_template_with_cursor(&expansion.replacement, &context)
        .map(|(text, _)| text)
        .map_err(|error| format!("Could not render this template: {error}"))
}

fn picker_copy_form_allowed(
    config: &Config,
    form: &PickerForm,
    clipboard_allowed: bool,
    clipboard_class: ClipboardContentClass,
) -> bool {
    let Some(expansion) = config
        .expansion
        .iter()
        .find(|expansion| expansion.id == form.expansion_id)
    else {
        return false;
    };
    clipboard_action_allowed(
        &config.organization,
        clipboard_class,
        ClipboardAction::ManualSnippetExport {
            verified_focus: false,
        },
    ) && clipboard_allowed
        && picker_availability_with_class(expansion, false, clipboard_allowed, clipboard_class)
            == Availability::NeedsInput
        && render_picker_form(config, form).is_ok()
}

impl SearchEntry {
    fn from_expansion(expansion: &ExpansionConfig, safe_direct_insert: bool) -> Self {
        Self::from_expansion_with_policy(expansion, safe_direct_insert, true)
    }

    fn from_expansion_with_policy(
        expansion: &ExpansionConfig,
        safe_direct_insert: bool,
        clipboard_fallback_allowed: bool,
    ) -> Self {
        let clipboard_class = classify_clipboard_content(
            &expansion.replacement,
            &SnippetLibrary::default(),
            expansion.command.is_some(),
        );
        Self::from_expansion_with_class(
            expansion,
            safe_direct_insert,
            clipboard_fallback_allowed,
            clipboard_class,
        )
    }

    fn from_expansion_with_class(
        expansion: &ExpansionConfig,
        safe_direct_insert: bool,
        clipboard_fallback_allowed: bool,
        clipboard_class: ClipboardContentClass,
    ) -> Self {
        Self {
            trigger: crate::library::trigger_search_text(expansion),
            description: expansion.description.to_lowercase(),
            app_scope: format_app_scope(&expansion.app_filter),
            // Eligibility does not change while the picker is open. Parse
            // forms and template variables once here instead of repeating
            // that work for every search edit.
            availability: picker_availability_with_class(
                expansion,
                safe_direct_insert,
                clipboard_fallback_allowed,
                clipboard_class,
            ),
            clipboard_class,
        }
    }

    /// Hide the entry when `available` is false: a snippet in a group the
    /// user switched off is treated like a disabled one.
    fn hidden_unless(mut self, available: bool) -> Self {
        if !available {
            self.availability = Availability::Hidden;
        }
        self
    }

    fn eligible(&self) -> bool {
        self.availability == Availability::Available
    }

    fn selectable(&self) -> bool {
        matches!(
            self.availability,
            Availability::Available | Availability::NeedsInput | Availability::RunsCommand
        )
    }
}

#[cfg(test)]
fn preview_dependencies(template: &str) -> PreviewDependencies {
    preview_dependencies_with_snippets(template, &SnippetLibrary::default())
}

#[cfg(test)]
fn preview_dependencies_with_snippets(
    template: &str,
    snippets: &SnippetLibrary,
) -> PreviewDependencies {
    let mut memo = HashMap::new();
    preview_dependencies_with_memo(template, snippets, &mut memo)
}

fn preview_dependencies_for_library(
    expansions: &[ExpansionConfig],
    snippets: &SnippetLibrary,
) -> Vec<PreviewDependencies> {
    let mut memo = HashMap::new();
    expansions
        .iter()
        .map(|expansion| {
            preview_dependencies_with_memo(&expansion.replacement, snippets, &mut memo)
        })
        .collect()
}

fn preview_dependencies_with_memo(
    template: &str,
    snippets: &SnippetLibrary,
    memo: &mut HashMap<String, PreviewDependencies>,
) -> PreviewDependencies {
    let mut dependencies = PreviewDependencies::default();
    collect_preview_dependencies(
        template,
        snippets,
        &mut HashSet::new(),
        memo,
        &mut dependencies,
    );
    // The renderer permits at most eight nested include edges. Any deeper
    // graph renders as unavailable and is conservatively kept out of cache.
    if dependencies.max_include_depth > 8 {
        dependencies.uncached = true;
    }
    dependencies
}

fn collect_preview_dependencies(
    template: &str,
    snippets: &SnippetLibrary,
    visiting: &mut HashSet<String>,
    memo: &mut HashMap<String, PreviewDependencies>,
    dependencies: &mut PreviewDependencies,
) {
    for name in template_variables(template) {
        if let Some(trigger) = name.strip_prefix("snippet:") {
            let trigger = trigger.trim();
            if !visiting.insert(trigger.to_owned()) {
                dependencies.uncached = true;
                dependencies.max_include_depth = dependencies.max_include_depth.max(1);
                continue;
            }
            let nested = if let Some(cached) = memo.get(trigger).copied() {
                cached
            } else if let Some(included) = snippets.get(trigger) {
                let mut nested = PreviewDependencies::default();
                collect_preview_dependencies(included, snippets, visiting, memo, &mut nested);
                memo.insert(trigger.to_owned(), nested);
                nested
            } else {
                // Match the renderer's error behavior conservatively: an
                // unresolved include must not become a persistent cached row.
                PreviewDependencies {
                    uncached: true,
                    max_include_depth: 0,
                    ..PreviewDependencies::default()
                }
            };
            visiting.remove(trigger);
            dependencies.utc_day |= nested.utc_day;
            dependencies.local_day |= nested.local_day;
            dependencies.second |= nested.second;
            dependencies.host_context |= nested.host_context;
            dependencies.uncached |= nested.uncached;
            dependencies.max_include_depth = dependencies
                .max_include_depth
                .max(1_usize.saturating_add(nested.max_include_depth));
            continue;
        }
        let clock = name.split(':').next().unwrap_or(name);
        if clock.contains('@') {
            // A zoned clock: its day and hour follow another zone's
            // changes, so refresh it as often as a clock with seconds.
            dependencies.second = true;
            continue;
        }
        let base = clock
            .find(['+', '-'])
            .map_or(clock, |offset| &clock[..offset]);
        match base {
            "date" => dependencies.utc_day = true,
            "local_date" => dependencies.local_day = true,
            "time" | "datetime" | "local_time" | "local_datetime" | "unix_timestamp" => {
                dependencies.second = true;
            }
            "username" | "hostname" => dependencies.host_context = true,
            _ if name == "clipboard"
                || name == "secret"
                || name == "uuid"
                || name.starts_with("uuid:")
                || name.starts_with("random:")
                || name.starts_with("choice:")
                || name.starts_with("env:")
                || name.starts_with("context:")
                || name.starts_with("field:")
                || name.starts_with("prompt:")
                || name.starts_with("datefield:")
                || name.starts_with("shellq:env:")
                || name.starts_with("shellq:context:")
                || name.starts_with("shellq:field:") =>
            {
                dependencies.uncached = true;
            }
            _ => {}
        }
    }
}

impl PreviewDependencies {
    fn key(self, context: &TemplateContext) -> PreviewKey {
        let hash = |value: &str| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            value.hash(&mut hasher);
            hasher.finish()
        };
        PreviewKey {
            utc_day: self.utc_day.then_some(context.unix_timestamp / 86_400),
            local_day: self
                .local_day
                .then(|| wayexpand_core::today_local_date().unwrap_or_default()),
            second: self.second.then_some(context.unix_timestamp),
            username: self.host_context.then(|| hash(&context.username)),
            hostname: self.host_context.then(|| hash(&context.hostname)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FocusTarget {
    generation: u64,
    token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FocusInfo {
    target: Option<FocusTarget>,
    atomic_replace_available: bool,
}

pub(crate) struct PickerApp {
    config: Config,
    /// Built once per configuration: includes and allowlisted environment
    /// variables resolve the same way the daemon resolves them.
    template_context: TemplateContext,
    /// Static template analysis for this immutable picker configuration.
    template_dependencies: Vec<TemplateDependencyMetadata>,
    config_revision: ConfigRevision,
    search_index: Vec<SearchEntry>,
    cached_query: Option<String>,
    cached_revision: Option<ConfigRevision>,
    cached_show_unavailable: Option<bool>,
    /// All matching candidates for the cached query, not only the visible top
    /// results. A longer query can safely filter this set because substring
    /// and subsequence matches are both monotonic under query extension.
    candidate_indices: Vec<usize>,
    preview_dependencies: Vec<PreviewDependencies>,
    preview_cache: HashMap<String, CachedPreview>,
    last_preview_context_refresh: Instant,
    ranked_scratch: Vec<(i64, usize)>,
    result_indices: Vec<usize>,
    strings: Strings,
    palette: Palette,
    query: String,
    pending_focus_acknowledgements: Vec<SyncSender<Option<bool>>>,
    focus_ack_deadline: Option<Instant>,
    selected: usize,
    safe_direct_insert: bool,
    clipboard_fallback_allowed: bool,
    /// Present for the live GUI picker so a copy-only handoff can refresh
    /// snippets and policy after another WayExpand window saved changes.
    config_path: Option<PathBuf>,
    copied: Option<String>,
    focus_requested: bool,
    target_focus: Option<FocusTarget>,
    insert_state: InsertState,
    workflow: Option<PickerWorkflow>,
    /// List snippets the picker cannot use (with their reason). On by
    /// default so nothing silently disappears; the user can hide them.
    show_unavailable: bool,
    /// Debug builds only: capture the window and exit (see `screenshot`).
    screenshot: Option<crate::screenshot::ScreenshotCapture>,
    /// Owns the per-session singleton socket and therefore this picker's
    /// clipboard lifetime. Tests and embedded instances leave this empty.
    picker_instance: Option<PickerInstance>,
}

enum PickerWorkflow {
    Form(PickerForm),
    ReviewAutomation { expansion_id: String },
}

struct PickerForm {
    expansion_id: String,
    fields: Vec<FormField>,
    values: FormValues,
}

enum InsertState {
    Ready,
    Delivered {
        trigger: String,
    },
    Waiting {
        trigger: String,
        text: String,
        receiver: Receiver<InsertOutcome>,
        handoff: InsertHandoff,
        /// The user asked to cancel after the daemon already had the insert.
        cancel_refused: bool,
    },
    Failed {
        trigger: String,
        text: String,
        error: String,
    },
    Uncertain {
        trigger: String,
        text: String,
        error: String,
    },
}

/// The parts of `InsertState` the picker shows, copied for one frame.
enum ShownInsertState {
    Delivered {
        trigger: String,
    },
    Waiting {
        trigger: String,
        cancel_refused: bool,
    },
    Failed {
        trigger: String,
        error: String,
        text: String,
    },
    Uncertain {
        trigger: String,
        error: String,
        text: String,
    },
    Ready,
}

impl PickerApp {
    fn clipboard_class_for_expansion(&self, expansion: &ExpansionConfig) -> ClipboardContentClass {
        let index = self
            .config
            .expansion
            .iter()
            .position(|candidate| candidate.id == expansion.id);
        index
            .and_then(|index| {
                self.template_dependencies
                    .get(index)
                    .map(|metadata| metadata.clipboard_class)
            })
            .unwrap_or_else(|| {
                classify_clipboard_content(
                    &expansion.replacement,
                    &self.template_context.snippets,
                    expansion.command.is_some(),
                )
            })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        config: Config,
        config_revision: ConfigRevision,
        language: Language,
        colorpack: ColorPack,
        dark: bool,
        safe_direct_insert: bool,
        clipboard_fallback_allowed: bool,
        target_focus: Option<FocusTarget>,
    ) -> Self {
        let template_context = config.template_context(None);
        let template_dependencies = config.template_dependency_metadata();
        let preview_dependencies =
            preview_dependencies_for_library(&config.expansion, &template_context.snippets);
        let search_index = config
            .expansion
            .iter()
            .enumerate()
            .map(|(index, expansion)| {
                let clipboard_class = template_dependencies
                    .get(index)
                    .map(|metadata| metadata.clipboard_class)
                    .unwrap_or_else(|| {
                        classify_clipboard_content(
                            &expansion.replacement,
                            &template_context.snippets,
                            expansion.command.is_some(),
                        )
                    });
                SearchEntry::from_expansion_with_class(
                    expansion,
                    safe_direct_insert,
                    clipboard_fallback_allowed,
                    clipboard_class,
                )
                .hidden_unless(config.group_enabled(&expansion.group))
            })
            .collect();
        Self {
            search_index,
            template_context,
            template_dependencies,
            config,
            config_revision,
            cached_query: None,
            cached_revision: None,
            cached_show_unavailable: None,
            candidate_indices: Vec::new(),
            preview_dependencies,
            preview_cache: HashMap::new(),
            last_preview_context_refresh: Instant::now(),
            ranked_scratch: Vec::new(),
            result_indices: Vec::new(),
            strings: Strings::new(language),
            palette: Palette::for_pack(colorpack, dark),
            query: String::new(),
            pending_focus_acknowledgements: Vec::new(),
            focus_ack_deadline: None,
            selected: 0,
            safe_direct_insert,
            clipboard_fallback_allowed,
            config_path: None,
            copied: None,
            focus_requested: false,
            target_focus,
            screenshot: None,
            picker_instance: None,
            insert_state: InsertState::Ready,
            workflow: None,
            show_unavailable: true,
        }
    }

    fn apply_instance_request(&mut self, request: PickerRequest) -> bool {
        if matches!(&self.insert_state, InsertState::Delivered { .. }) {
            self.insert_state = InsertState::Ready;
        }
        let Ok(policy) = wayexpand_core::load_organization_policy() else {
            self.clipboard_fallback_allowed = false;
            self.safe_direct_insert = false;
            self.rebuild_search_index();
            return false;
        };
        if request == PickerRequest::Focus {
            if let Some(path) = self.config_path.clone() {
                if self
                    .refresh_copy_only_config_with_policy(&path, &policy)
                    .is_err()
                {
                    self.clipboard_fallback_allowed = false;
                    self.safe_direct_insert = false;
                    self.target_focus = None;
                    self.rebuild_search_index();
                    return false;
                }
                self.rebuild_search_index();
            }
            return true;
        }
        self.apply_copy_only_request_with_policy(&policy)
    }

    fn apply_copy_only_request_with_policy(
        &mut self,
        policy: &wayexpand_core::OrganizationPolicy,
    ) -> bool {
        if let Some(path) = self.config_path.clone() {
            if self
                .refresh_copy_only_config_with_policy(&path, policy)
                .is_err()
            {
                self.clipboard_fallback_allowed = false;
                self.rebuild_search_index();
                return false;
            }
        }
        if !self.clipboard_fallback_allowed {
            self.rebuild_search_index();
            return false;
        }
        self.safe_direct_insert = false;
        self.target_focus = None;
        self.rebuild_search_index();
        true
    }

    fn refresh_copy_only_config_with_policy(
        &mut self,
        path: &Path,
        policy: &wayexpand_core::OrganizationPolicy,
    ) -> anyhow::Result<()> {
        let (config, revision) = load_picker_config(path, policy)
            .map_err(|error| anyhow::anyhow!("could not refresh picker configuration: {error}"))?;
        self.clipboard_fallback_allowed =
            clipboard_fallback_allowed_by_policy(&config.organization);
        self.config_revision = revision;
        self.template_context = config.template_context(None);
        self.template_dependencies = config.template_dependency_metadata();
        self.preview_dependencies =
            preview_dependencies_for_library(&config.expansion, &self.template_context.snippets);
        self.config = config;
        self.preview_cache.clear();
        self.cached_query = None;
        self.cached_revision = None;
        self.cached_show_unavailable = None;
        self.candidate_indices.clear();
        self.result_indices.clear();
        Ok(())
    }

    fn rebuild_search_index(&mut self) {
        self.search_index = self
            .config
            .expansion
            .iter()
            .enumerate()
            .map(|(index, expansion)| {
                SearchEntry::from_expansion_with_class(
                    expansion,
                    self.safe_direct_insert,
                    self.clipboard_fallback_allowed,
                    self.template_dependencies
                        .get(index)
                        .map(|metadata| metadata.clipboard_class)
                        .unwrap_or_else(|| {
                            classify_clipboard_content(
                                &expansion.replacement,
                                &self.template_context.snippets,
                                expansion.command.is_some(),
                            )
                        }),
                )
                .hidden_unless(self.config.group_enabled(&expansion.group))
            })
            .collect();
        self.cached_query = None;
        self.cached_revision = None;
        self.cached_show_unavailable = None;
        self.candidate_indices.clear();
        self.result_indices.clear();
        self.selected = 0;
    }

    /// Cache matching snippet indices, best match first. Snippets the picker
    /// cannot use rank after every usable one and show why; snippets the user
    /// turned off are left out.
    fn refresh_results(&mut self) {
        let query = self.query.trim().to_lowercase();
        let same_revision = self.cached_revision.as_ref() == Some(&self.config_revision);
        let same_visibility = self.cached_show_unavailable == Some(self.show_unavailable);
        if self.cached_query.as_deref() == Some(query.as_str()) && same_revision && same_visibility
        {
            return;
        }
        if !same_revision {
            self.preview_cache.clear();
        }
        let incremental = same_revision
            && same_visibility
            && self.cached_query.as_ref().is_some_and(|previous| {
                query.len() > previous.len() && query.starts_with(previous)
            });
        if !incremental {
            self.candidate_indices.clear();
        }
        self.ranked_scratch.clear();
        if incremental {
            let search_index = &self.search_index;
            let ranked_scratch = &mut self.ranked_scratch;
            self.candidate_indices.retain(|index| {
                let entry = &search_index[*index];
                if let Some(score) = score_normalized(&query, &entry.trigger, &entry.description) {
                    let score = if entry.selectable() {
                        score
                    } else {
                        score - UNAVAILABLE_PENALTY
                    };
                    ranked_scratch.push((score, *index));
                    true
                } else {
                    false
                }
            });
        } else {
            for (index, entry) in self.search_index.iter().enumerate() {
                if entry.availability == Availability::Hidden
                    || !self.show_unavailable && !entry.selectable()
                {
                    continue;
                }
                if let Some(score) = score_normalized(&query, &entry.trigger, &entry.description) {
                    let score = if entry.selectable() {
                        score
                    } else {
                        score - UNAVAILABLE_PENALTY
                    };
                    self.candidate_indices.push(index);
                    self.ranked_scratch.push((score, index));
                }
            }
        }
        top_ranked_into(
            &mut self.ranked_scratch,
            MAX_RESULTS,
            &mut self.result_indices,
        );
        self.cached_query = Some(query);
        self.cached_revision = Some(self.config_revision.clone());
        self.cached_show_unavailable = Some(self.show_unavailable);
    }

    fn choose(&mut self, ctx: &egui::Context, expansion: &ExpansionConfig) {
        if self.safe_direct_insert && expansion.is_keyboard_matchable() {
            let Some(target_focus) = self.target_focus.clone() else {
                self.insert_state = InsertState::Failed {
                    trigger: expansion.trigger.clone(),
                    text: String::new(),
                    error: self.strings.picker_message(&PickerMessage::FocusUnknown),
                };
                return;
            };
            let (sender, receiver) = mpsc::channel();
            let trigger = expansion.trigger.clone();
            let worker_trigger = trigger.clone();
            let handoff = InsertHandoff::new();
            let worker_handoff = handoff.clone();
            let spawned = thread::Builder::new()
                .name("wayexpand-picker-insert".into())
                .spawn(move || {
                    let outcome = wait_for_focus_and_insert(
                        &mut ControlSocket,
                        &target_focus,
                        &worker_trigger,
                        &worker_handoff,
                        INSERT_TIMING,
                    );
                    let _ = sender.send(outcome);
                });
            if let Err(error) = spawned {
                self.insert_state = InsertState::Failed {
                    trigger,
                    text: String::new(),
                    error: self
                        .strings
                        .picker_message(&PickerMessage::WorkerStartFailed(error.to_string())),
                };
                return;
            }
            self.insert_state = InsertState::Waiting {
                trigger,
                // The daemon owns the execution context, including the
                // current clipboard and dynamic values. Do not render a
                // second, incomplete copy in the picker before delegating.
                text: String::new(),
                receiver,
                handoff,
                cancel_refused: false,
            };
            // Step aside so the compositor returns focus to the window the
            // picker was opened from; the worker inserts only once that
            // exact window has focus again.
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            return;
        }
        let class = self.clipboard_class_for_expansion(expansion);
        if !self.current_manual_export_allowed(class) {
            self.insert_state = InsertState::Failed {
                trigger: expansion.trigger.clone(),
                text: String::new(),
                error: self
                    .strings
                    .picker_message(&PickerMessage::CopyNotAllowedByPolicy),
            };
            return;
        }
        // Preview context is intentionally separate from execution context.
        // Refresh this at selection time so date/time values do not reflect
        // when the picker happened to open. Clipboard fallback has no daemon
        // reader, so it renders with the values available to this process.
        let text = match self.clipboard_text(expansion) {
            Ok(text) => text,
            Err(error) => {
                self.insert_state = InsertState::Failed {
                    trigger: expansion.trigger.clone(),
                    text: String::new(),
                    error,
                };
                return;
            }
        };
        // No daemon to type for us: offer the text on the clipboard. The
        // window stays open because a Wayland clipboard is served by the
        // process that set it.
        self.copied = Some(copy_snippet(ctx, text, &expansion.trigger));
    }

    fn activate_entry(&mut self, ctx: &egui::Context, expansion: &ExpansionConfig) {
        let clipboard_class = self.clipboard_class_for_expansion(expansion);
        match picker_availability_with_class(
            expansion,
            self.safe_direct_insert,
            self.clipboard_fallback_allowed,
            clipboard_class,
        ) {
            Availability::Available => self.choose(ctx, expansion),
            Availability::NeedsInput => match picker_form(expansion) {
                Ok(form) => self.workflow = Some(PickerWorkflow::Form(form)),
                Err(error) => {
                    self.insert_state = InsertState::Failed {
                        trigger: expansion.trigger.clone(),
                        text: String::new(),
                        error,
                    }
                }
            },
            Availability::RunsCommand => {
                self.workflow = Some(PickerWorkflow::ReviewAutomation {
                    expansion_id: expansion.id.clone(),
                });
            }
            Availability::Hidden
            | Availability::InvalidTemplate
            | Availability::PolicyRestricted
            | Availability::AppRestricted
            | Availability::ReadsClipboard => {}
        }
    }

    /// Render a snippet for the clipboard with the values available to this
    /// process; the clipboard has no daemon to render it.
    fn clipboard_text(&self, expansion: &ExpansionConfig) -> Result<String, String> {
        let context = self.config.template_context(None);
        render_template_with_cursor(&expansion.replacement, &context)
            .map(|(text, _)| text)
            .map_err(|error| {
                self.strings
                    .picker_message(&PickerMessage::RenderFailed(error.to_string()))
            })
    }

    /// Why copying `trigger` after an unsuccessful or uncertain insert is
    /// blocked: organization policy, or a snippet copy-only mode would hide
    /// it (app-restricted, or reading the clipboard or a secret). A failed
    /// insert must never widen what can reach the clipboard.
    fn fallback_copy_blocked(&self, trigger: &str) -> Option<String> {
        if !self.current_manual_export_allowed_for_trigger(trigger) {
            return Some(
                self.strings
                    .picker_message(&PickerMessage::CopyNotAllowedByPolicy),
            );
        }
        let expansion = self
            .config
            .expansion
            .iter()
            .find(|expansion| expansion.trigger == trigger)?;
        (!picker_expansion_is_eligible(expansion, false)
            || !self.config.group_enabled(&expansion.group))
        .then(|| {
            self.strings
                .picker_message(&PickerMessage::CopyNotAllowedForSnippet)
        })
    }

    fn current_manual_export_allowed_for_trigger(&self, trigger: &str) -> bool {
        let Some(expansion) = self
            .config
            .expansion
            .iter()
            .find(|item| item.trigger == trigger)
        else {
            return false;
        };
        self.current_manual_export_allowed(self.clipboard_class_for_expansion(expansion))
    }

    fn current_manual_export_allowed(&self, class: ClipboardContentClass) -> bool {
        let Ok(administrator_policy) = wayexpand_core::load_organization_policy() else {
            return false;
        };
        let mut effective = self.config.clone();
        if effective
            .apply_administrator_policy(&administrator_policy)
            .is_err()
        {
            return false;
        }
        clipboard_action_allowed(
            &effective.organization,
            class,
            ClipboardAction::ManualSnippetExport {
                verified_focus: false,
            },
        )
    }

    /// The text a user explicitly chooses to copy, after the same checks as
    /// [`Self::fallback_copy_blocked`].
    fn fallback_copy_text(&self, trigger: &str, text: &str) -> Result<String, String> {
        if let Some(reason) = self.fallback_copy_blocked(trigger) {
            return Err(reason);
        }
        let expansion = self
            .config
            .expansion
            .iter()
            .find(|expansion| expansion.trigger == trigger)
            .ok_or_else(|| self.strings.picker_message(&PickerMessage::SnippetGone))?;
        if text.is_empty() {
            self.clipboard_text(expansion)
        } else {
            Ok(text.to_owned())
        }
    }

    /// The cached one-line preview of the snippet at `index`. Takes an index
    /// rather than a snippet so the result list can borrow each snippet
    /// instead of cloning it on every repaint.
    fn preview_at(&mut self, index: usize) -> String {
        if self.last_preview_context_refresh.elapsed() >= PREVIEW_CONTEXT_REFRESH {
            self.template_context = self.config.template_context(None);
            self.last_preview_context_refresh = Instant::now();
        }
        let expansion = &self.config.expansion[index];
        if expansion.command.is_some() {
            return self.strings.picker_review_no_execution().to_owned();
        }
        if !clipboard_action_allowed(
            &self.config.organization,
            self.search_index[index].clipboard_class,
            ClipboardAction::Preview,
        ) {
            return self
                .strings
                .picker_message(&PickerMessage::CopyNotAllowedForSnippet);
        }
        let dependencies = self.preview_dependencies[index];
        if !dependencies.uncached {
            let key = dependencies.key(&self.template_context);
            if let Some(preview) = self.preview_cache.get(&expansion.id) {
                if preview.key == key {
                    return preview.text.clone();
                }
            }
            let preview = self.render_preview(index);
            self.preview_cache.insert(
                expansion.id.clone(),
                CachedPreview {
                    key,
                    text: preview.clone(),
                },
            );
            preview
        } else {
            self.render_preview(index)
        }
    }

    fn render_preview(&self, index: usize) -> String {
        let rendered = render_template_preview(
            &self.config.expansion[index].replacement,
            &self.template_context,
            512,
        )
        .unwrap_or_else(|_| "(preview unavailable)".to_owned());
        let preview = rendered
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(90)
            .collect::<String>();
        preview
    }

    fn poll_insert(&mut self, ctx: &egui::Context) {
        let state = std::mem::replace(&mut self.insert_state, InsertState::Ready);
        let InsertState::Waiting {
            trigger,
            text,
            receiver,
            handoff,
            cancel_refused,
        } = state
        else {
            self.insert_state = state;
            return;
        };
        let failed = |error: String| InsertState::Failed {
            trigger: trigger.clone(),
            text: text.clone(),
            error,
        };
        match receiver.try_recv() {
            Ok(InsertOutcome::OutputAcknowledged) => {
                self.insert_state = InsertState::Delivered {
                    trigger: trigger.clone(),
                };
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
            }
            Ok(InsertOutcome::Cancelled) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Ok(InsertOutcome::Failed(message)) => {
                self.insert_state = failed(self.strings.picker_message(&message));
                bring_back(ctx);
            }
            Ok(InsertOutcome::Uncertain(message)) => {
                self.insert_state = InsertState::Uncertain {
                    trigger,
                    text,
                    error: self.strings.picker_message(&message),
                };
                bring_back(ctx);
            }
            Err(TryRecvError::Empty) => {
                self.insert_state = InsertState::Waiting {
                    trigger,
                    text,
                    receiver,
                    handoff,
                    cancel_refused,
                };
                ctx.request_repaint_after(FOCUS_POLL_INTERVAL);
            }
            Err(TryRecvError::Disconnected) => {
                self.insert_state = InsertState::Uncertain {
                    trigger,
                    text,
                    error: self.strings.picker_message(&PickerMessage::WorkerStopped),
                };
                bring_back(ctx);
            }
        }
    }

    fn render_workflow(&mut self, ctx: &egui::Context) {
        let Some(workflow) = self.workflow.take() else {
            return;
        };
        match workflow {
            PickerWorkflow::Form(mut form) => {
                let Some(expansion) = self
                    .config
                    .expansion
                    .iter()
                    .find(|expansion| expansion.id == form.expansion_id)
                else {
                    return;
                };
                let form_class = self.clipboard_class_for_expansion(expansion);
                let trigger = expansion.trigger.clone();
                let title = if expansion.description.is_empty() {
                    expansion.trigger.clone()
                } else {
                    expansion.description.clone()
                };
                let mut open = true;
                let mut copy_text = None;
                let mut copy_requested = false;
                let mut back = false;
                egui::Window::new(self.strings.picker_form_title())
                    .id(egui::Id::new("picker_template_form"))
                    .collapsible(false)
                    .resizable(true)
                    .default_width(520.0)
                    .open(&mut open)
                    .show(ctx, |ui| {
                        ui.label(RichText::new(title).strong());
                        ui.add_space(8.0);
                        egui::ScrollArea::vertical()
                            .max_height(260.0)
                            .show(ui, |ui| {
                                for (index, field) in form.fields.iter().enumerate() {
                                    ui.push_id(("picker_form_field", index), |ui| {
                                        ui.label(&field.label);
                                        let value = form.values.get_mut_or_default(&field.key);
                                        match &field.kind {
                                            FormFieldKind::Text { .. } => {
                                                ui.add(
                                                    TextEdit::singleline(value)
                                                        .desired_width(f32::INFINITY),
                                                );
                                            }
                                            FormFieldKind::Choice { options, .. } => {
                                                egui::ComboBox::from_id_salt("value")
                                                    .selected_text(&*value)
                                                    .width(ui.available_width())
                                                    .show_ui(ui, |ui| {
                                                        for option in options {
                                                            ui.selectable_value(
                                                                value,
                                                                option.clone(),
                                                                option,
                                                            );
                                                        }
                                                    });
                                            }
                                            FormFieldKind::Date { .. } => {
                                                ui.add(
                                                    TextEdit::singleline(value)
                                                        .hint_text("YYYY-MM-DD")
                                                        .desired_width(f32::INFINITY),
                                                );
                                            }
                                        }
                                    });
                                    ui.add_space(5.0);
                                }
                            });

                        match render_picker_form(&self.config, &form) {
                            Ok(rendered) => {
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(self.strings.picker_form_preview()).strong(),
                                );
                                let mut preview = rendered.clone();
                                egui::ScrollArea::vertical()
                                    .max_height(170.0)
                                    .show(ui, |ui| {
                                        ui.add(
                                            TextEdit::multiline(&mut preview)
                                                .code_editor()
                                                .desired_width(f32::INFINITY)
                                                .interactive(false),
                                        );
                                    });
                                copy_text = Some(rendered);
                            }
                            Err(error) => {
                                ui.colored_label(self.palette.warning, error);
                            }
                        }
                        if !self.clipboard_fallback_allowed {
                            ui.colored_label(
                                self.palette.warning,
                                self.strings
                                    .picker_message(&PickerMessage::CopyNotAllowedByPolicy),
                            );
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let can_copy = self.clipboard_fallback_allowed
                                && copy_text.is_some()
                                && picker_copy_form_allowed(
                                    &self.config,
                                    &form,
                                    self.clipboard_fallback_allowed,
                                    form_class,
                                );
                            if ui
                                .add_enabled(
                                    can_copy,
                                    egui::Button::new(self.strings.picker_copy_output()),
                                )
                                .clicked()
                            {
                                copy_requested = true;
                            }
                            if ui.button(self.strings.picker_back_to_results()).clicked() {
                                back = true;
                            }
                        });
                    });
                if !open || back {
                    self.workflow = None;
                } else {
                    if copy_requested && self.clipboard_fallback_allowed {
                        if let Some(text) = copy_text {
                            if self.current_manual_export_allowed(form_class)
                                && picker_copy_form_allowed(
                                    &self.config,
                                    &form,
                                    self.clipboard_fallback_allowed,
                                    form_class,
                                )
                            {
                                self.copied = Some(copy_snippet(ctx, text, &trigger));
                                self.workflow = None;
                                return;
                            }
                        }
                    }
                    self.workflow = Some(PickerWorkflow::Form(form));
                }
            }
            PickerWorkflow::ReviewAutomation { expansion_id } => {
                let Some(expansion) = self
                    .config
                    .expansion
                    .iter()
                    .find(|expansion| expansion.id == expansion_id)
                else {
                    return;
                };
                let mut open = true;
                let mut back = false;
                egui::Window::new(self.strings.picker_review_title())
                    .id(egui::Id::new("picker_automation_review"))
                    .collapsible(false)
                    .resizable(true)
                    .default_width(520.0)
                    .open(&mut open)
                    .show(ctx, |ui| {
                        ui.label(RichText::new(&expansion.trigger).monospace().strong());
                        if !expansion.description.is_empty() {
                            ui.label(&expansion.description);
                        }
                        ui.add_space(8.0);
                        ui.colored_label(
                            self.palette.warning,
                            self.strings.picker_review_no_execution(),
                        );
                        if let Some(command) = expansion.command.as_ref() {
                            ui.add_space(8.0);
                            if let Some(action) = command.action.as_deref() {
                                ui.label(RichText::new("Named action").strong());
                                ui.monospace(action);
                            } else {
                                ui.label(RichText::new("Program").strong());
                                ui.monospace(&command.program);
                            }
                            if !command.args.is_empty() {
                                ui.label(RichText::new("Arguments").strong());
                                egui::ScrollArea::vertical()
                                    .max_height(140.0)
                                    .show(ui, |ui| {
                                        for (index, argument) in command.args.iter().enumerate() {
                                            ui.monospace(format!("{index}: {argument}"));
                                        }
                                    });
                            }
                            ui.label(format!("Timeout: {} ms", command.timeout_ms));
                        }
                        ui.add_space(10.0);
                        if ui.button(self.strings.picker_back_to_results()).clicked() {
                            back = true;
                        }
                    });
                if open && !back {
                    self.workflow = Some(PickerWorkflow::ReviewAutomation { expansion_id });
                }
            }
        }
    }

    /// Escape, Cancel, or closing the window. A pending insert is cancelled
    /// if the daemon does not have it yet; otherwise the picker stays open
    /// and reports what really happened.
    /// Decide a close request while an insert may be pending, cancelling
    /// it when nothing has been sent yet.
    fn close_requested(&mut self) -> CloseDecision {
        if let InsertState::Waiting {
            handoff,
            cancel_refused,
            ..
        } = &mut self.insert_state
        {
            if !handoff.cancel() {
                *cancel_refused = true;
                return CloseDecision::KeepOpen;
            }
        }
        CloseDecision::Close
    }

    fn cancel(&mut self, ctx: &egui::Context) {
        if let InsertState::Waiting {
            handoff,
            cancel_refused,
            ..
        } = &mut self.insert_state
        {
            if !handoff.cancel() {
                *cancel_refused = true;
                return;
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

/// Load the same effective library the daemon expands: the primary config,
/// user snippets, organization layers, and installed packs, all under the
/// administrator's policy. The picker must expose every active snippet, not
/// just the editable primary file.
fn load_picker_config(
    path: &Path,
    policy: &wayexpand_core::OrganizationPolicy,
) -> anyhow::Result<(Config, ConfigRevision)> {
    // Opening the picker never writes the library (WX-1229-03): legacy
    // snippet IDs get deterministic in-memory values, as in every other
    // inspection; the daemon persists them when it activates the library.
    let loaded = Config::load_read_only(path)
        .map_err(|error| anyhow::anyhow!("{}", error.safe_summary()))?;
    let base_source = loaded.source().to_owned();
    let revision = loaded.revision;
    if !wayexpand_core::serves_standard_layers(path) {
        // `WAYEXPAND_CONFIG` or another explicit library: the daemon serves
        // that file alone, so offering layer snippets would insert text it
        // does not expand.
        let mut config = loaded.config;
        config
            .apply_administrator_policy(policy)
            .map_err(|error| anyhow::anyhow!("{}", error.safe_summary()))?;
        return Ok((config, revision));
    }
    let user_policy = loaded.config.organization.clone();
    let fleet = wayexpand_core::FleetConfig::load_standard_with_base_source_and_policy(
        loaded.config,
        &base_source,
        policy,
        wayexpand_core::LibraryLoadMode::Inspect,
    )
    .map_err(|error| anyhow::anyhow!("{}", error.safe_summary()))?;
    Ok((
        picker_config_from_fleet(fleet, user_policy, policy)?,
        revision,
    ))
}

fn picker_config_from_fleet(
    fleet: wayexpand_core::FleetConfig,
    user_policy: wayexpand_core::OrganizationPolicy,
    administrator_policy: &wayexpand_core::OrganizationPolicy,
) -> anyhow::Result<Config> {
    let mut config = fleet.config;
    // Fleet layers carry snippets and settings, never user policy. Preserve
    // the primary file's policy exactly as the previous picker loader did,
    // then reapply administrator policy so it remains authoritative.
    config.organization = user_policy;
    config
        .apply_administrator_policy(administrator_policy)
        .map_err(|error| anyhow::anyhow!("{}", error.safe_summary()))?;
    Ok(config)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Up,
    Down,
    /// Stay if usable, else the nearest usable row below, else above.
    Settle,
}

/// The row a keyboard step lands on, skipping rows the picker cannot use.
/// Without a usable row in that direction the selection stays put.
fn step_to_usable(usable: &[bool], from: usize, step: Step) -> usize {
    let below = || (from + 1..usable.len()).find(|row| usable[*row]);
    let above = || (0..from).rev().find(|row| usable[*row]);
    match step {
        Step::Down => below().unwrap_or(from),
        Step::Up => above().unwrap_or(from),
        Step::Settle if usable.get(from).copied().unwrap_or(false) => from,
        Step::Settle => below().or_else(above).unwrap_or(from),
    }
}

/// Whether a request to close the picker may go ahead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseDecision {
    Close,
    /// The daemon already has the insert: stay until its result is shown.
    KeepOpen,
}

/// Show a minimized picker again after a failed insert, so its explanation
/// and Copy instead are not lost. Wayland may not let a client restore
/// itself, so it also asks for the user's attention.
fn bring_back(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
        egui::UserAttentionType::Critical,
    ));
}

impl eframe::App for PickerApp {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let focus_request = if let Some(instance) = self.picker_instance.as_ref() {
            instance.set_repaint_context(ctx.clone());
            instance.take_focus_request()
        } else {
            None
        };
        if let Some((request, focus_acknowledgements)) = focus_request {
            if self.apply_instance_request(request) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
                ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("picker_search")));
                self.pending_focus_acknowledgements
                    .extend(focus_acknowledgements);
                self.focus_ack_deadline = Some(Instant::now() + PICKER_FOCUS_CONFIRM_TIMEOUT);
            } else {
                for acknowledgement in focus_acknowledgements {
                    let _ = acknowledgement.send(None);
                }
            }
        }
        if !self.pending_focus_acknowledgements.is_empty() {
            let focused = ctx.input(|input| input.viewport().focused == Some(true));
            let focus_failed = self
                .focus_ack_deadline
                .is_some_and(|deadline| Instant::now() >= deadline);
            if focused || focus_failed {
                let acknowledgements = std::mem::take(&mut self.pending_focus_acknowledgements);
                self.focus_ack_deadline = None;
                for acknowledgement in acknowledgements {
                    let _ = acknowledgement.send(Some(focused));
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        let palette = self.palette;
        if let Some(capture) = self.screenshot.as_mut() {
            // `search` stages a query so the capture shows ranked results.
            if capture.take_view().as_deref() == Some("search") {
                self.query = "c".into();
            }
            capture.tick(&ctx);
        }
        self.poll_insert(&ctx);
        self.refresh_results();
        let result_indices = self.result_indices.clone();
        let count = result_indices.len();
        let ready = matches!(self.insert_state, InsertState::Ready);
        let (up, down, enter, escape) = ctx.input(|input| {
            (
                input.key_pressed(egui::Key::ArrowUp),
                input.key_pressed(egui::Key::ArrowDown),
                input.key_pressed(egui::Key::Enter),
                input.key_pressed(egui::Key::Escape),
            )
        });
        if escape && self.workflow.take().is_none() {
            self.cancel(&ctx);
        }
        // Closing the window follows the same policy as Escape: an insert
        // not yet sent is cancelled and the window closes; one the daemon
        // already has keeps the picker open until its result is known.
        if ctx.input(|input| input.viewport().close_requested())
            && self.close_requested() == CloseDecision::KeepOpen
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            bring_back(&ctx);
        }
        // Arrow keys move between usable rows only; an unusable row stays
        // listed with its reason but is never a stop on the way.
        let usable_rows: Vec<bool> = result_indices
            .iter()
            .map(|index| self.search_index[*index].selectable())
            .collect();
        self.selected = self.selected.min(count.saturating_sub(1));
        if down {
            self.selected = step_to_usable(&usable_rows, self.selected, Step::Down);
        }
        if up {
            self.selected = step_to_usable(&usable_rows, self.selected, Step::Up);
        }
        if !usable_rows.get(self.selected).copied().unwrap_or(false) {
            self.selected = step_to_usable(&usable_rows, self.selected, Step::Settle);
        }
        // Enter and clicks either copy/insert a plain snippet, open a form,
        // or open a read-only automation review. Blocked entries remain
        // visible with their reason and are never actionable.
        let usable = |index: usize| self.search_index[index].selectable();
        let mut chosen = (ready && enter && count > 0)
            .then(|| result_indices[self.selected])
            .filter(|index| usable(*index));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(palette.background)
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(root, |ui| {
                let search_id = egui::Id::new("picker_search");
                let response = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .id(search_id)
                        .hint_text(self.strings.picker_hint())
                        .font(egui::TextStyle::Heading)
                        .margin(egui::Margin::symmetric(12, 10))
                        .desired_width(f32::INFINITY),
                );
                if response.changed() {
                    self.selected = 0;
                    self.copied = None;
                }
                if !self.focus_requested || !response.has_focus() {
                    response.request_focus();
                    self.focus_requested = true;
                }
                theme::card(ui, &palette, |ui| {
                    ui.set_width(ui.available_width());
                    let instruction = if self.safe_direct_insert {
                        self.strings.picker_action_insert()
                    } else {
                        self.strings.picker_action_copy()
                    };
                    ui.label(RichText::new(instruction).small());
                    if let Some(trigger) = self.copied.as_deref() {
                        ui.add_space(4.0);
                        ui.colored_label(
                            palette.success,
                            RichText::new(self.strings.picker_copied(trigger)),
                        );
                    }
                });
                ui.add_space(8.0);
                let has_unavailable = self
                    .search_index
                    .iter()
                    .any(|entry| entry.availability != Availability::Hidden && !entry.selectable());
                if has_unavailable
                    && ui
                        .checkbox(
                            &mut self.show_unavailable,
                            RichText::new(self.strings.picker_show_unavailable())
                                .small()
                                .color(palette.muted),
                        )
                        .changed()
                {
                    // The cached ranking was built with the other setting.
                    self.cached_query = None;
                    self.selected = 0;
                    response.request_focus();
                }
                ui.add_space(10.0);

                let mut fallback_error = None;
                // Copy what the cards show out of the state, so the failure
                // card's buttons can update the picker while it renders.
                let shown_state = match &self.insert_state {
                    InsertState::Delivered { trigger } => ShownInsertState::Delivered {
                        trigger: trigger.clone(),
                    },
                    InsertState::Waiting {
                        trigger,
                        cancel_refused,
                        ..
                    } => ShownInsertState::Waiting {
                        trigger: trigger.clone(),
                        cancel_refused: *cancel_refused,
                    },
                    InsertState::Failed {
                        trigger,
                        error,
                        text,
                    } => ShownInsertState::Failed {
                        trigger: trigger.clone(),
                        error: error.clone(),
                        text: text.clone(),
                    },
                    InsertState::Uncertain {
                        trigger,
                        error,
                        text,
                    } => ShownInsertState::Uncertain {
                        trigger: trigger.clone(),
                        error: error.clone(),
                        text: text.clone(),
                    },
                    InsertState::Ready => ShownInsertState::Ready,
                };
                match &shown_state {
                    ShownInsertState::Delivered { trigger } => {
                        theme::card(ui, &palette, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(self.strings.picker_insert_delivered(trigger))
                                    .strong()
                                    .color(palette.success),
                            );
                            ui.label(self.strings.picker_insert_delivered_detail());
                            if ui.button(self.strings.picker_done()).clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
                        ui.add_space(10.0);
                    }
                    ShownInsertState::Waiting {
                        trigger,
                        cancel_refused,
                    } => {
                        theme::card(ui, &palette, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(self.strings.picker_inserting(trigger)).strong(),
                            );
                            if *cancel_refused {
                                ui.colored_label(
                                    palette.warning,
                                    self.strings.picker_too_late_to_cancel(),
                                );
                            } else {
                                ui.label(self.strings.picker_waiting_for_focus());
                                if ui.button(self.strings.picker_cancel()).clicked() {
                                    self.cancel(&ctx);
                                }
                            }
                        });
                        ui.add_space(10.0);
                    }
                    ShownInsertState::Failed {
                        trigger,
                        error,
                        text,
                    } => {
                        theme::card(ui, &palette, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(self.strings.picker_insert_failed())
                                    .strong()
                                    .color(palette.warning),
                            );
                            ui.label(error);
                            let copy_blocked = self.fallback_copy_blocked(trigger);
                            if let Some(reason) = &copy_blocked {
                                ui.label(RichText::new(reason).small().color(palette.muted));
                            }
                            ui.horizontal(|ui| {
                                // A failed direct insert keeps no rendered text
                                // (the daemon renders for itself), so render
                                // the clipboard copy now, under the same rules
                                // as copy-only mode.
                                if copy_blocked.is_none()
                                    && ui.button(self.strings.picker_copy_instead()).clicked()
                                {
                                    match self.fallback_copy_text(trigger, text) {
                                        Ok(rendered) => {
                                            self.copied =
                                                Some(copy_snippet(&ctx, rendered, trigger));
                                        }
                                        Err(message) => fallback_error = Some(message),
                                    }
                                }
                                if ui.button(self.strings.picker_cancel()).clicked() {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            });
                        });
                        ui.add_space(10.0);
                    }
                    ShownInsertState::Uncertain {
                        trigger,
                        error,
                        text,
                    } => {
                        theme::card(ui, &palette, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(self.strings.picker_insert_uncertain())
                                    .strong()
                                    .color(palette.warning),
                            );
                            ui.colored_label(palette.warning, error);
                            let copy_blocked = self.fallback_copy_blocked(trigger);
                            if let Some(reason) = &copy_blocked {
                                ui.label(RichText::new(reason).small().color(palette.muted));
                            }
                            ui.horizontal(|ui| {
                                if copy_blocked.is_none()
                                    && ui.button(self.strings.picker_copy_after_check()).clicked()
                                {
                                    match self.fallback_copy_text(trigger, text) {
                                        Ok(rendered) => {
                                            self.copied =
                                                Some(copy_snippet(&ctx, rendered, trigger));
                                        }
                                        Err(message) => fallback_error = Some(message),
                                    }
                                }
                                if ui.button(self.strings.picker_cancel()).clicked() {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            });
                        });
                        ui.add_space(10.0);
                    }
                    ShownInsertState::Ready => {}
                }
                if let Some(error) = fallback_error {
                    match &mut self.insert_state {
                        InsertState::Failed { error: shown, .. }
                        | InsertState::Uncertain { error: shown, .. } => *shown = error,
                        _ => {}
                    }
                }

                let footer_height = 30.0;
                egui::ScrollArea::vertical()
                    .max_height(ui.available_height() - footer_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if result_indices.is_empty() {
                            ui.add_space(24.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new(self.strings.picker_no_results())
                                        .color(palette.muted),
                                );
                            });
                        }
                        for (index, expansion_index) in result_indices.iter().copied().enumerate() {
                            let preview = self.preview_at(expansion_index);
                            let expansion = &self.config.expansion[expansion_index];
                            let selected = index == self.selected;
                            let availability = self.search_index[expansion_index].availability;
                            let field_count = if availability == Availability::NeedsInput {
                                form_fields(&expansion.replacement).map_or(0, |fields| fields.len())
                            } else {
                                0
                            };
                            let status = self.strings.picker_entry_status(
                                availability,
                                field_count,
                                self.safe_direct_insert && availability == Availability::Available,
                                expansion.delivery == ExpansionDelivery::GenerateOnly,
                            );
                            let response = picker_row(
                                ui,
                                &palette,
                                &preview,
                                &self.search_index[expansion_index].app_scope,
                                &self.strings,
                                expansion,
                                &status,
                                selected,
                                self.strings.picker_unavailable_reason(availability),
                            );
                            if selected && (up || down) {
                                response.scroll_to_me(None);
                            }
                            if response.hovered() && ui.input(|input| input.pointer.is_moving()) {
                                self.selected = index;
                            }
                            if ready
                                && response.clicked()
                                && self.search_index[expansion_index].selectable()
                            {
                                chosen = Some(expansion_index);
                            }
                        }
                    });

                ui.separator();
                if self.copied.is_none() {
                    ui.horizontal(|ui| {
                        let (text, color) = if self.safe_direct_insert {
                            (self.strings.picker_footer_daemon(), palette.muted)
                        } else {
                            (self.strings.picker_footer_clipboard(), palette.warning)
                        };
                        ui.label(RichText::new(text).small().color(color));
                    });
                }
            });
        if let Some(expansion_index) = chosen {
            let expansion = self.config.expansion[expansion_index].clone();
            self.activate_entry(&ctx, &expansion);
        }
        self.render_workflow(&ctx);
    }
}

#[allow(clippy::too_many_arguments)]
fn picker_row(
    ui: &mut egui::Ui,
    palette: &Palette,
    preview: &str,
    app_scope: &str,
    strings: &Strings,
    expansion: &ExpansionConfig,
    status: &str,
    selected: bool,
    unavailable: Option<&str>,
) -> egui::Response {
    // Show what will be typed, not template syntax: `{{date}}` becomes the
    // date and the `{{cursor}}` marker disappears.
    let first_line = preview;
    let fill = if selected {
        palette.accent_weak
    } else {
        Color32::TRANSPARENT
    };
    let frame = egui::Frame::new()
        .fill(fill)
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(&expansion.trigger)
                        .monospace()
                        .strong()
                        .color(if unavailable.is_some() {
                            palette.muted
                        } else {
                            palette.accent
                        }),
                );
                if !expansion.description.is_empty() {
                    ui.label(&expansion.description);
                }
                if !expansion.category.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Blend against the row's own fill: `pill` otherwise
                        // assumes the panel color and draws a dark box on
                        // the highlighted row.
                        let row = theme::blend_over(fill, palette.background);
                        theme::pill(
                            ui,
                            &expansion.category,
                            palette.accent,
                            theme::blend_over(theme::tint(palette.accent, 56), row),
                        );
                    });
                }
            });
            ui.label(
                RichText::new(status)
                    .small()
                    .color(if unavailable.is_some() {
                        palette.warning
                    } else {
                        palette.accent
                    }),
            );
            if let Some(reason) = unavailable {
                ui.label(RichText::new(reason).small().color(palette.warning));
                return;
            }
            if expansion.command.is_some() {
                ui.label(
                    RichText::new(strings.picker_review_no_execution())
                        .small()
                        .color(palette.muted),
                );
            } else {
                ui.add(
                    egui::Label::new(RichText::new(first_line).small().color(palette.muted))
                        .truncate(),
                );
            }
            if !app_scope.is_empty() {
                ui.label(
                    RichText::new(strings.picker_app_scope(app_scope))
                        .small()
                        .color(palette.warning),
                );
            }
        });
    // An unusable row is not a button: no click, no pointing hand, and
    // assistive technology hears its reason rather than an action.
    let usable = unavailable.is_none();
    let response = ui.interact(
        frame.response.rect,
        ui.id().with(("picker_row", &expansion.trigger)),
        if usable {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    response.widget_info(|| {
        if usable {
            egui::WidgetInfo::selected(
                egui::WidgetType::Button,
                true,
                selected,
                expansion.trigger.as_str(),
            )
        } else {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Label,
                false,
                format!("{}: {}", expansion.trigger, unavailable.unwrap_or_default()),
            )
        }
    });
    if usable {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

fn format_app_scope(filters: &[String]) -> String {
    filters
        .iter()
        .map(|filter| match wayexpand_core::AppFilter::parse(filter) {
            Some(wayexpand_core::AppFilter::AppIdExact(value)) => {
                format!("app ID {value}")
            }
            Some(wayexpand_core::AppFilter::AppIdGlob(value)) => {
                format!("app ID matching {value}")
            }
            Some(wayexpand_core::AppFilter::TitleContains(value)) => {
                format!("window title containing {value:?}")
            }
            Some(wayexpand_core::AppFilter::ProcessExecutableExact(value)) => {
                format!("process executable {value:?}")
            }
            Some(wayexpand_core::AppFilter::ProcessNameExact(value)) => {
                format!("mutable process name (lower assurance) {value:?}")
            }
            None => format!("configured filter {filter:?}"),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Who decides a pending direct insert: the user cancelling it, or the
/// worker handing it to the daemon. Both change the state under one lock, so
/// exactly one of them wins. Once the daemon has the request it cannot be
/// withdrawn, and the picker says so instead of claiming a cancel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandoffState {
    Waiting,
    Cancelled,
    Submitted,
}

#[derive(Clone)]
struct InsertHandoff(Arc<Mutex<HandoffState>>);

impl InsertHandoff {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(HandoffState::Waiting)))
    }

    fn state(&self) -> HandoffState {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The user cancels. True when nothing was or will be sent; false when
    /// the worker had already handed the insert to the daemon.
    fn cancel(&self) -> bool {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match *state {
            HandoffState::Waiting | HandoffState::Cancelled => {
                *state = HandoffState::Cancelled;
                true
            }
            HandoffState::Submitted => false,
        }
    }

    /// The worker is about to send the insert. False when it was cancelled,
    /// in which case nothing may be sent.
    fn begin_submit(&self) -> bool {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *state == HandoffState::Waiting {
            *state = HandoffState::Submitted;
            true
        } else {
            false
        }
    }
}

/// What the insert worker reports back to the picker.
#[derive(Debug, PartialEq, Eq)]
enum InsertOutcome {
    /// The daemon's output backend acknowledged the text. The application's
    /// resulting document is not observed; only the user can confirm it.
    OutputAcknowledged,
    /// The user cancelled before anything was sent.
    Cancelled,
    /// The request was refused before insertion.
    Failed(PickerMessage),
    /// The request may have modified the target, but its outcome was lost.
    Uncertain(PickerMessage),
}

/// Everything the picker tells the user about an insert or a copy. The
/// worker thread has no language settings, so it reports one of these and
/// the window renders it in the user's language (`Strings::picker_message`).
/// Details carried as strings come from the system and stay as they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PickerMessage {
    FocusUnknown,
    WorkerStartFailed(String),
    WorkerStopped,
    RenderFailed(String),
    CopyNotAllowedByPolicy,
    CopyNotAllowedForSnippet,
    SnippetGone,
    OlderService,
    CallFailed(String),
    Refused(String),
    FocusNotReturned,
    LostContact(String),
    UnexpectedReply(String),
    NotConfirmed(u64),
    LostTrack,
    Uncertain,
    NotInserted(wayexpand_core::InsertFailure),
}

impl PickerMessage {
    fn delivery_uncertain(&self) -> bool {
        matches!(
            self,
            Self::WorkerStopped
                | Self::CallFailed(_)
                | Self::LostContact(_)
                | Self::UnexpectedReply(_)
                | Self::NotConfirmed(_)
                | Self::LostTrack
                | Self::Uncertain
        )
    }
}

/// The daemon calls the insert worker makes, so tests can drive it.
trait PickerDaemon {
    fn focus(&mut self) -> Option<FocusTarget>;
    fn insert_tracked(&mut self, target: &FocusTarget, trigger: &str) -> Result<String, String>;
    fn insert_result(&mut self, id: u64) -> Result<String, String>;
}

struct ControlSocket;

impl PickerDaemon for ControlSocket {
    fn focus(&mut self) -> Option<FocusTarget> {
        crate::runtime::control_command(wayexpand_core::DaemonOperation::Focus)
            .ok()
            .and_then(|response| focus_target_from_response(&response))
            .and_then(|info| info.target)
    }

    fn insert_tracked(&mut self, target: &FocusTarget, trigger: &str) -> Result<String, String> {
        crate::runtime::insert_target_tracked(target.generation, &target.token, trigger)
            .map_err(|error| error.to_string())
    }

    fn insert_result(&mut self, id: u64) -> Result<String, String> {
        crate::runtime::insert_result(id).map_err(|error| error.to_string())
    }
}

/// Timing for the insert worker; tests shorten it.
#[derive(Clone, Copy)]
struct InsertTiming {
    focus_timeout: Duration,
    focus_poll: Duration,
    delivery_timeout: Duration,
    delivery_poll: Duration,
}

const INSERT_TIMING: InsertTiming = InsertTiming {
    focus_timeout: FOCUS_RETURN_TIMEOUT,
    focus_poll: FOCUS_POLL_INTERVAL,
    delivery_timeout: DELIVERY_TIMEOUT,
    delivery_poll: DELIVERY_POLL_INTERVAL,
};

/// Wait for focus to return to the window the picker was opened from, send
/// the insert unless the user cancelled first, and wait for the daemon to
/// report its outcome (an output acknowledgement at best; the application's
/// document is not observed).
fn wait_for_focus_and_insert(
    daemon: &mut dyn PickerDaemon,
    target_focus: &FocusTarget,
    trigger: &str,
    handoff: &InsertHandoff,
    timing: InsertTiming,
) -> InsertOutcome {
    let deadline = Instant::now() + timing.focus_timeout;
    loop {
        if handoff.state() == HandoffState::Cancelled {
            return InsertOutcome::Cancelled;
        }
        if let Some(current) = daemon.focus() {
            if focus_returned_to_target(target_focus, &current) {
                if !handoff.begin_submit() {
                    return InsertOutcome::Cancelled;
                }
                let response = match daemon.insert_tracked(&current, trigger) {
                    Ok(response) => response,
                    Err(error) => {
                        return InsertOutcome::Uncertain(PickerMessage::CallFailed(error));
                    }
                };
                if let Some(id) = wayexpand_core::parse_insert_scheduled_id(&response) {
                    return wait_for_delivery(daemon, id, timing);
                }
                if response.starts_with("unknown command") {
                    // An older daemon cannot report delivery. Closing on its
                    // untracked "insert scheduled" would claim a success
                    // nobody observed, so send nothing.
                    return InsertOutcome::Failed(PickerMessage::OlderService);
                }
                return InsertOutcome::Failed(PickerMessage::Refused(
                    response.trim_end().to_owned(),
                ));
            }
        }
        if Instant::now() >= deadline {
            return InsertOutcome::Failed(PickerMessage::FocusNotReturned);
        }
        thread::sleep(timing.focus_poll);
    }
}

/// Poll the daemon until it reports what became of insert `id`.
fn wait_for_delivery(
    daemon: &mut dyn PickerDaemon,
    id: u64,
    timing: InsertTiming,
) -> InsertOutcome {
    let deadline = Instant::now() + timing.delivery_timeout;
    loop {
        let response = match daemon.insert_result(id) {
            Ok(response) => response,
            Err(error) => return InsertOutcome::Uncertain(PickerMessage::LostContact(error)),
        };
        let Ok(state) = wayexpand_core::InsertDelivery::parse_response(&response, id) else {
            return InsertOutcome::Uncertain(PickerMessage::UnexpectedReply(
                response.trim_end().to_owned(),
            ));
        };
        match delivery_verdict(state) {
            Some(Ok(())) => return InsertOutcome::OutputAcknowledged,
            Some(Err(message)) if message.delivery_uncertain() => {
                return InsertOutcome::Uncertain(message);
            }
            Some(Err(message)) => return InsertOutcome::Failed(message),
            None => {}
        }
        if Instant::now() >= deadline {
            return InsertOutcome::Uncertain(PickerMessage::NotConfirmed(
                timing.delivery_timeout.as_secs(),
            ));
        }
        thread::sleep(timing.delivery_poll);
    }
}

/// What the picker does with a reported insert state: `None` keeps waiting,
/// `Ok` closes the picker, and `Err` is classified as a definite refusal or
/// an uncertain outcome before it is shown.
fn delivery_verdict(
    state: Option<wayexpand_core::InsertDelivery>,
) -> Option<Result<(), PickerMessage>> {
    use wayexpand_core::InsertDelivery;
    let Some(state) = state else {
        return Some(Err(PickerMessage::LostTrack));
    };
    match state {
        InsertDelivery::Pending => None,
        InsertDelivery::Delivered => Some(Ok(())),
        InsertDelivery::Uncertain => Some(Err(PickerMessage::Uncertain)),
        InsertDelivery::Failed(failure) => Some(Err(PickerMessage::NotInserted(failure))),
    }
}

fn focus_returned_to_target(target: &FocusTarget, current: &FocusTarget) -> bool {
    current.token == target.token && current.generation > target.generation
}

/// Run the picker. Insertion remains inside the picker until the guarded
/// focus handoff succeeds, so a safe failure remains visible to the user.
pub(crate) fn run(path: PathBuf, copy_only: bool) -> anyhow::Result<()> {
    // A second launcher raises the live picker and exits. Keeping one process
    // per session is also necessary for clipboard managers that request the
    // Wayland selection after the copy operation has completed.
    let Some(picker_instance) = PickerInstance::acquire(copy_only)? else {
        return Ok(());
    };
    // The desktop action can be the user's first launch. Give a pristine
    // install the full first-run guide (which creates the tutorial snippet)
    // instead of opening an empty picker against a config that does not exist.
    if primary_config_is_missing(&path)? {
        drop(picker_instance);
        let executable = std::env::current_exe()?;
        std::process::Command::new(executable)
            .arg(&path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|error| anyhow::anyhow!("could not open first-run setup: {error}"))?;
        return Ok(());
    }
    let policy = wayexpand_core::load_organization_policy()
        .map_err(|error| anyhow::anyhow!("could not load organization policy: {error}"))?;
    let (config, config_revision) = load_picker_config(&path, &policy)
        .map_err(|error| anyhow::anyhow!("configuration invalid: {error}"))?;
    // The default external policy preserves user-embedded policy. Evaluate the
    // merged config so copy-only delivery observes the same effective policy
    // as automatic matching and insertion.
    let clipboard_fallback_allowed = clipboard_fallback_allowed_by_policy(&config.organization);
    let prefs = crate::settings::load_gui_prefs();
    let focus_info = if !picker_needs_daemon_focus(copy_only) {
        None
    } else {
        crate::runtime::control_command(wayexpand_core::DaemonOperation::Focus)
            .ok()
            .and_then(|response| focus_target_from_response(&response))
    };
    let (target_focus, safe_direct_insert) = picker_focus_state(focus_info, copy_only);
    if !safe_direct_insert && !clipboard_fallback_allowed {
        anyhow::bail!(
            "Quick Picker cannot copy snippets under organization policy requiring a verified insertion target"
        );
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("WayExpand — Insert snippet")
            .with_app_id("io.github.cyberducttape.WayExpand.Picker")
            .with_inner_size([640.0, 440.0])
            .with_min_inner_size([420.0, 260.0])
            .with_icon(crate::app_icon()),
        ..Default::default()
    };
    let picker_config_path = path.clone();
    eframe::run_native(
        "WayExpand picker",
        options,
        Box::new(move |creation_context| {
            crate::fonts::install(&creation_context.egui_ctx);
            theme::install_pack(
                &creation_context.egui_ctx,
                prefs.colorpack,
                prefs.font_scale,
            );
            let dark = prefs
                .dark_mode
                .unwrap_or_else(|| creation_context.egui_ctx.theme() == egui::Theme::Dark);
            creation_context.egui_ctx.set_theme(if dark {
                egui::ThemePreference::Dark
            } else {
                egui::ThemePreference::Light
            });
            let mut app = PickerApp::new(
                config,
                config_revision,
                prefs.language,
                prefs.colorpack,
                dark,
                safe_direct_insert,
                clipboard_fallback_allowed,
                target_focus,
            );
            app.config_path = Some(picker_config_path);
            app.screenshot = crate::screenshot::ScreenshotCapture::from_env();
            picker_instance.ready.store(true, Ordering::Release);
            app.picker_instance = Some(picker_instance);
            Ok(Box::new(app))
        }),
    )
    .map_err(|error| anyhow::anyhow!("picker failed: {error}"))?;
    Ok(())
}

fn primary_config_is_missing(path: &Path) -> anyhow::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn picker_focus_state(
    focus_info: Option<FocusInfo>,
    copy_only: bool,
) -> (Option<FocusTarget>, bool) {
    if copy_only {
        return (None, false);
    }
    focus_info
        .map(|info| {
            // A target-verification signal alone does not prevent concurrent
            // input from interleaving between erase and insert. Keep picker
            // output on the clipboard/manual-paste path until replacement is
            // atomic or a non-atomic route is certified end to end.
            let safe_direct_insert = info.atomic_replace_available && info.target.is_some();
            (info.target, safe_direct_insert)
        })
        // A missing or malformed focus response proves neither daemon
        // availability nor exact window identity. Keep the picker honest in
        // clipboard-only mode instead of presenting a false guarantee.
        .unwrap_or((None, false))
}

fn picker_needs_daemon_focus(copy_only: bool) -> bool {
    !copy_only
}

fn copy_snippet(ctx: &egui::Context, text: String, trigger: &str) -> String {
    // Keep the picker alive after this command: Wayland clipboard ownership
    // belongs to this process, so closing it here can invalidate the paste.
    ctx.copy_text(text);
    trigger.to_owned()
}

fn clipboard_fallback_allowed_by_policy(policy: &wayexpand_core::OrganizationPolicy) -> bool {
    clipboard_action_allowed(
        policy,
        ClipboardContentClass::public_text(),
        ClipboardAction::ManualSnippetExport {
            verified_focus: false,
        },
    )
}

/// What the Quick Picker would do with a snippet if it opened now. The main
/// window shows this beside the typed-trigger state, because the two differ
/// on most routes: triggers can expand while the picker can only copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickerReadiness {
    /// Enter types the snippet into the window the picker was opened from.
    TypesDirectly,
    /// Enter copies the snippet for the user to paste, for this reason.
    Copies(CopyReason),
    /// Policy forbids copying and the picker cannot type here either.
    Unavailable(CopyReason),
}

/// Why the Quick Picker cannot type directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyReason {
    /// No WayExpand service answers, so nothing can type for the picker.
    ServiceOff,
    /// The typing route cannot replace text in one step.
    NotAtomic,
    /// No exact identity for the window the picker was opened from.
    NoWindowIdentity,
}

/// What organization policy lets the Quick Picker do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PickerPolicy {
    /// Copying for a manual paste is allowed when the picker cannot type.
    pub(crate) clipboard_allowed: bool,
    /// The daemon withholds the focused window from control clients
    /// (`disable_control_socket_mutations`), so the picker has no target.
    pub(crate) focus_withheld: bool,
}

impl PickerPolicy {
    /// Merge the administrator policy into the user's embedded one the way
    /// `Config::apply_administrator_policy` does. An unreadable
    /// administrator policy forbids everything: the picker itself refuses
    /// to start then.
    pub(crate) fn merge(
        user: &wayexpand_core::OrganizationPolicy,
        administrator: Option<&wayexpand_core::OrganizationPolicy>,
    ) -> Self {
        let Some(administrator) = administrator else {
            return Self {
                clipboard_allowed: false,
                focus_withheld: true,
            };
        };
        let effective = user.with_administrator_policy(administrator);
        Self {
            clipboard_allowed: clipboard_fallback_allowed_by_policy(&effective),
            focus_withheld: effective.disable_control_socket_mutations,
        }
    }
}

/// The picker's direct-insert rule (`picker_focus_state`), read from the
/// daemon status the main window already polls: atomic replacement and an
/// exact window identity the daemon will share, all required.
/// `daemon_status` is `None` while no service answers.
pub(crate) fn picker_readiness(
    daemon_status: Option<&str>,
    policy: PickerPolicy,
) -> PickerReadiness {
    let field = |name: &str| {
        daemon_status.and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        })
    };
    let reason = if daemon_status.is_none() {
        Some(CopyReason::ServiceOff)
    } else if field("inject_atomic_replace") != Some("true") {
        Some(CopyReason::NotAtomic)
    } else if policy.focus_withheld || field("window_identity_exact") != Some("true") {
        Some(CopyReason::NoWindowIdentity)
    } else {
        None
    };
    match reason {
        None => PickerReadiness::TypesDirectly,
        Some(reason) if policy.clipboard_allowed => PickerReadiness::Copies(reason),
        Some(reason) => PickerReadiness::Unavailable(reason),
    }
}

fn picker_expansion_is_eligible(expansion: &ExpansionConfig, safe_direct_insert: bool) -> bool {
    expansion.is_keyboard_matchable()
        && SearchEntry::from_expansion(expansion, safe_direct_insert).eligible()
}

fn focus_target_from_response(response: &str) -> Option<FocusInfo> {
    let focus = wayexpand_core::DaemonFocus::parse(response)?;
    Some(FocusInfo {
        target: focus
            .verified_target()
            .map(|(generation, token)| FocusTarget {
                generation,
                token: token.to_owned(),
            }),
        atomic_replace_available: focus.atomic_replace,
    })
}

/// Indices of the `limit` best `(score, index)` pairs: best score first,
/// then library order. Only the kept results are fully sorted, so a large
/// library pays O(n) per query change instead of O(n log n).
#[cfg(test)]
fn top_ranked(mut ranked: Vec<(i64, usize)>, limit: usize) -> Vec<usize> {
    let mut result = Vec::new();
    top_ranked_into(&mut ranked, limit, &mut result);
    result
}

/// Keep the ranking allocation reusable across query edits. Large libraries
/// can produce many matches, while the picker only displays a small prefix;
/// clearing this scratch vector retains its high-water capacity for the next
/// keystroke.
fn top_ranked_into(ranked: &mut Vec<(i64, usize)>, limit: usize, result: &mut Vec<usize>) {
    result.clear();
    let order = |a: &(i64, usize), b: &(i64, usize)| b.0.cmp(&a.0).then(a.1.cmp(&b.1));
    if limit == 0 {
        ranked.clear();
        return;
    }
    if ranked.len() > limit {
        ranked.select_nth_unstable_by(limit - 1, order);
        ranked.truncate(limit);
    }
    ranked.sort_unstable_by(order);
    result.extend(ranked.iter().map(|(_, index)| *index));
    ranked.clear();
}

#[cfg(test)]
mod tests {
    use super::PickerMessage;
    use super::{
        clipboard_fallback_allowed_by_policy, copy_only_picker_available, copy_snippet,
        delivery_verdict, focus_returned_to_target, focus_target_from_response, format_app_scope,
        picker_availability_with_policy, picker_copy_form_allowed, picker_expansion_is_eligible,
        picker_focus_state, picker_form, picker_needs_daemon_focus, render_picker_form, score,
        top_ranked, top_ranked_into, Availability, FocusInfo, FocusTarget, SearchEntry,
        MAX_RESULTS,
    };
    use super::{PickerInstance, PickerRequest};

    #[test]
    fn copy_only_picker_launcher_requires_a_selectable_policy_allowed_entry() {
        let mut config = Config::parse("").unwrap();
        assert!(!copy_only_picker_available(&config, true));
        assert!(!copy_only_picker_available(&config, false));

        let mut expansion = ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":private".into(),
            replacement: "{{secret}}".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: String::new(),
            tags: Vec::new(),
            category: String::new(),
            app_filter: Vec::new(),
            match_mode: MatchMode::Immediate,
            command: None,
            enabled: true,
            propagate_case: false,
            aliases: Vec::new(),
            output_file: None,
        };
        config.expansion.push(expansion.clone());
        assert!(!copy_only_picker_available(&config, true));

        expansion.replacement = "Safe text".into();
        config.expansion.clear();
        config.expansion.push(expansion.clone());
        assert!(copy_only_picker_available(&config, true));
        assert!(!copy_only_picker_available(&config, false));

        expansion.app_filter.push("org.example.App".into());
        config.expansion.clear();
        config.expansion.push(expansion);
        assert!(!copy_only_picker_available(&config, true));
    }

    #[test]
    fn picker_readiness_requires_gui_initialization() {
        use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::atomic::Ordering};

        let dir: PathBuf = wayexpand_core::short_temp_dir().join(format!(
            "wayexpand-picker-ready-test-{}-{}",
            unsafe { libc::geteuid() },
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.join("picker.sock");
        let instance = PickerInstance::acquire_at(&socket, false)
            .unwrap()
            .expect("test owns the picker");

        assert!(!super::picker_is_ready_at(&socket).unwrap());
        instance.ready.store(true, Ordering::Release);
        assert!(super::picker_is_ready_at(&socket).unwrap());

        drop(instance);
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn picker_launches_focus_the_single_live_instance_and_cleanup_releases_ownership() {
        use std::{
            fs,
            io::{Read, Write},
            os::unix::fs::PermissionsExt,
            os::unix::net::UnixStream,
            path::PathBuf,
            thread,
            time::{Duration, Instant},
        };

        let dir: PathBuf = wayexpand_core::short_temp_dir().join(format!(
            "wayexpand-picker-singleton-test-{}-{}",
            unsafe { libc::geteuid() },
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.join("picker.sock");

        let primary = PickerInstance::acquire_at(&socket, false)
            .unwrap()
            .expect("first launch owns the picker");
        let socket_for_second_launch = socket.clone();
        let second_launch =
            thread::spawn(move || PickerInstance::acquire_at(&socket_for_second_launch, false));

        let deadline = Instant::now() + Duration::from_secs(1);
        let mut request = None;
        while request.is_none() && Instant::now() < deadline {
            request = primary.take_focus_request();
            thread::sleep(Duration::from_millis(5));
        }
        let (kind, acknowledgements) = request.expect("second launch notifies the live picker");
        assert_eq!(kind, PickerRequest::Focus);
        for acknowledgement in acknowledgements {
            let _ = acknowledgement.send(Some(true));
        }
        assert!(second_launch.join().unwrap().unwrap().is_none());

        let mut split_request = UnixStream::connect(&socket).unwrap();
        split_request.write_all(b"fo").unwrap();
        thread::sleep(Duration::from_millis(25));
        split_request.write_all(b"cus").unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut split_queued = None;
        while split_queued.is_none() && Instant::now() < deadline {
            split_queued = primary.take_focus_request();
            thread::sleep(Duration::from_millis(5));
        }
        let (kind, split_acknowledgements) = split_queued.expect("split request is queued");
        assert_eq!(kind, PickerRequest::Focus);
        for acknowledgement in split_acknowledgements {
            let _ = acknowledgement.send(Some(true));
        }
        let mut response = [0u8; 1];
        split_request.read_exact(&mut response).unwrap();
        assert_eq!(response[0], super::PICKER_FOCUS_ACK);
        drop(split_request);

        let socket_for_copy_request = socket.clone();
        let copy_request =
            thread::spawn(move || super::request_existing_picker(&socket_for_copy_request, true));
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut copy_request_kind = None;
        while copy_request_kind.is_none() && Instant::now() < deadline {
            copy_request_kind = primary
                .take_focus_request()
                .map(|(kind, acknowledgements)| {
                    for acknowledgement in acknowledgements {
                        let _ = acknowledgement.send(Some(true));
                    }
                    kind
                });
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(copy_request_kind, Some(PickerRequest::CopyOnly));
        assert!(copy_request.join().unwrap().unwrap());

        let (focus_sender, focus_requests) = std::sync::mpsc::sync_channel(1);
        let focus_state =
            std::sync::Arc::new(std::sync::Mutex::new(super::FocusRequestState::default()));
        let mut responses = Vec::new();
        for index in 0..3 {
            let (acknowledgement, response) = std::sync::mpsc::sync_channel(1);
            assert!(super::queue_focus_request(
                &focus_sender,
                &focus_state,
                if index == 0 {
                    PickerRequest::Focus
                } else {
                    PickerRequest::CopyOnly
                },
                acknowledgement
            ));
            responses.push(response);
        }
        assert_eq!(focus_requests.try_recv().unwrap(), PickerRequest::Focus);
        assert!(focus_state.lock().unwrap().copy_only);
        assert!(matches!(
            focus_requests.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        let acknowledgements = {
            let mut state = focus_state.lock().unwrap();
            state.pending = false;
            assert!(
                state.copy_only,
                "coalesced requests retain copy-only intent"
            );
            state.copy_only = false;
            std::mem::take(&mut state.acknowledgements)
        };
        assert_eq!(acknowledgements.len(), responses.len());
        for acknowledgement in acknowledgements {
            let _ = acknowledgement.send(Some(true));
        }
        for response in responses {
            assert_eq!(response.recv().unwrap(), Some(true));
        }
        assert!(primary.take_focus_request().is_none());
        drop(primary);
        assert!(!socket.exists(), "closing the picker removes its socket");
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn rejected_focus_request_is_not_reported_as_success() {
        use std::{
            fs,
            io::Write,
            os::unix::{fs::PermissionsExt, net::UnixListener},
            path::PathBuf,
            thread,
        };

        let dir: PathBuf = wayexpand_core::short_temp_dir().join(format!(
            "wayexpand-picker-rejected-focus-test-{}-{}",
            unsafe { libc::geteuid() },
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = dir.join("picker.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert_eq!(
                super::read_focus_request(&mut stream),
                Some(PickerRequest::Focus)
            );
            stream.write_all(&[super::PICKER_FOCUS_REJECTED]).unwrap();
        });

        let error = super::request_existing_picker(&socket, false).unwrap_err();
        assert!(error
            .to_string()
            .contains("could not accept the focus request"));
        worker.join().unwrap();

        // A live picker that the compositor would not focus is still the
        // one picker: the second launch succeeds without starting another.
        let worker = {
            fs::remove_file(&socket).unwrap();
            let listener = UnixListener::bind(&socket).unwrap();
            thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                assert_eq!(
                    super::read_focus_request(&mut stream),
                    Some(PickerRequest::Focus)
                );
                stream
                    .write_all(&[super::PICKER_FOCUS_UNCONFIRMED])
                    .unwrap();
            })
        };
        assert_eq!(
            super::request_existing_picker_focus(&socket, false).unwrap(),
            Some(super::ExistingPickerFocus::Unconfirmed)
        );
        worker.join().unwrap();

        fs::remove_file(&socket).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert_eq!(
                super::read_focus_request(&mut stream),
                Some(PickerRequest::CopyOnly)
            );
            stream.write_all(&[super::PICKER_REQUEST_REJECTED]).unwrap();
        });
        let error = super::request_existing_picker(&socket, true).unwrap_err();
        assert!(error
            .to_string()
            .contains("clipboard copying is disabled by policy"));
        worker.join().unwrap();

        fs::remove_file(&socket).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert_eq!(
                super::read_focus_request(&mut stream),
                Some(PickerRequest::Focus)
            );
            stream.write_all(&[super::PICKER_REQUEST_REJECTED]).unwrap();
        });
        let error = super::request_existing_picker(&socket, false).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("could not refresh its configuration or policy"));
        assert!(!message.contains("clipboard copying is disabled"));
        worker.join().unwrap();
        fs::remove_file(&socket).unwrap();
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn top_ranked_matches_a_full_sort() {
        // Many ties exercise the library-order tie-break across the cut.
        let ranked: Vec<(i64, usize)> = (0..500)
            .map(|index| ((index * 37 % 11) as i64, index))
            .collect();
        let mut expected = ranked.clone();
        expected.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        for limit in [0, 1, 60, 499, 500, 600] {
            let want: Vec<usize> = expected
                .iter()
                .take(limit)
                .map(|&(_, index)| index)
                .collect();
            assert_eq!(top_ranked(ranked.clone(), limit), want, "limit {limit}");
        }
    }

    #[test]
    fn top_ranked_reuses_scratch_capacity_between_queries() {
        let mut ranked: Vec<(i64, usize)> = (0..10_000)
            .map(|index| ((index % 31) as i64, index))
            .collect();
        let mut result = Vec::with_capacity(MAX_RESULTS);
        let expected = top_ranked(ranked.clone(), MAX_RESULTS);

        top_ranked_into(&mut ranked, MAX_RESULTS, &mut result);

        assert_eq!(result, expected);
        let retained_capacity = ranked.capacity();
        assert!(retained_capacity >= 10_000);
        assert!(ranked.is_empty());

        ranked.extend((0..10_000).map(|index| ((index % 17) as i64, index)));
        top_ranked_into(&mut ranked, MAX_RESULTS, &mut result);
        assert_eq!(result.len(), MAX_RESULTS);
        assert_eq!(ranked.capacity(), retained_capacity);
    }

    use wayexpand_core::{Config, ExpansionConfig, MatchMode};

    #[test]
    fn trigger_matches_outrank_description_and_subsequence_matches() {
        let exact = score(";sig", ";sig", "Email signature").unwrap();
        let prefix = score("sig", ";sig", "Email signature").unwrap();
        let described = score("email", ";s", "Email signature").unwrap();
        let scattered = score("sg", ";sig", "").unwrap();
        assert!(exact > prefix, "{exact} {prefix}");
        assert!(prefix > described, "{prefix} {described}");
        assert!(described > scattered, "{described} {scattered}");
        assert_eq!(score("zz", ";sig", "Email signature"), None);
        assert_eq!(score("  ", ";sig", ""), Some(0));
        assert!(score("SIG", ";sig", "").is_some(), "matching ignores case");
    }

    #[test]
    fn substring_position_uses_characters_for_ascii_and_multibyte_text() {
        assert_eq!(score("a", "éa", ""), score("a", "xa", ""));
        assert_eq!(score("a", "", "éa"), score("a", "", "xa"));
    }

    #[test]
    fn focus_target_parser_fails_closed_for_missing_or_empty_tokens() {
        assert_eq!(
            focus_target_from_response(
                "focus_generation=4\nfocus_token=abcd\nfocus_identity=exact\natomic_replace=true\nverified_replace=true\n",
            ),
            Some(FocusInfo {
                target: Some(FocusTarget {
                    generation: 4,
                    token: "abcd".into(),
                }),
                atomic_replace_available: true,
            })
        );
        assert_eq!(
            focus_target_from_response(
                "focus_generation=4\nfocus_token=\nfocus_identity=unavailable\natomic_replace=false\nverified_replace=false\n",
            ),
            Some(FocusInfo {
                target: None,
                atomic_replace_available: false,
            })
        );
        assert_eq!(focus_target_from_response("running\n"), None);
    }

    #[test]
    fn missing_focus_response_does_not_claim_exact_identity() {
        assert_eq!(picker_focus_state(None, false), (None, false));
    }

    #[test]
    fn picker_uses_direct_insertion_only_for_atomic_exact_targets() {
        let atomic = focus_target_from_response(
            "focus_generation=4\nfocus_token=abcd\nfocus_identity=exact\natomic_replace=true\nverified_replace=true\n",
        )
        .unwrap();
        assert!(picker_focus_state(Some(atomic), false).1);

        let focus = focus_target_from_response(
            "focus_generation=4\nfocus_token=abcd\nfocus_identity=exact\natomic_replace=false\nverified_replace=true\n",
        )
        .unwrap();
        assert_eq!(
            picker_focus_state(Some(focus), false),
            (
                Some(FocusTarget {
                    generation: 4,
                    token: "abcd".into(),
                }),
                false
            )
        );

        let unverified = focus_target_from_response(
            "focus_generation=4\nfocus_token=abcd\nfocus_identity=exact\natomic_replace=false\nverified_replace=false\n",
        )
        .unwrap();
        assert!(!picker_focus_state(Some(unverified), false).1);
    }

    #[test]
    fn picker_handoff_rejects_a_different_window_with_the_same_app_and_title() {
        // The app/title metadata is intentionally identical; the focus token
        // represents the backend's stronger per-window identity.
        let target = FocusTarget {
            generation: 4,
            token: "window-a".into(),
        };
        let same_app_and_title_other_window = FocusTarget {
            generation: 5,
            token: "window-b".into(),
        };
        let original_window_regained = FocusTarget {
            generation: 6,
            token: "window-a".into(),
        };

        assert!(!focus_returned_to_target(
            &target,
            &same_app_and_title_other_window
        ));
        assert!(focus_returned_to_target(&target, &original_window_regained));
    }

    #[test]
    fn clipboard_snippets_are_hidden_without_a_daemon_reader() {
        let expansion = ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":clip".into(),
            replacement: "{{clipboard}}".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: String::new(),
            tags: Vec::new(),
            category: String::new(),
            app_filter: Vec::new(),
            match_mode: MatchMode::Immediate,
            command: None,
            enabled: true,
            propagate_case: false,
            aliases: Vec::new(),
            output_file: None,
        };
        assert!(!picker_expansion_is_eligible(&expansion, false));
        assert!(picker_expansion_is_eligible(&expansion, true));
    }

    #[test]
    fn copy_only_picker_never_requests_direct_insertion() {
        let (target, direct_insert) = picker_focus_state(
            Some(FocusInfo {
                target: Some(FocusTarget {
                    generation: 7,
                    token: "opaque-test-token".into(),
                }),
                atomic_replace_available: true,
            }),
            true,
        );
        assert!(target.is_none());
        assert!(!direct_insert);
    }

    #[test]
    fn copy_only_picker_does_not_require_a_running_daemon() {
        assert!(!picker_needs_daemon_focus(true));
        assert!(picker_needs_daemon_focus(false));
        assert_eq!(picker_focus_state(None, true), (None, false));
    }

    #[test]
    fn copy_action_transfers_the_rendered_text_to_the_clipboard_and_keeps_trigger_state() {
        let context = eframe::egui::Context::default();
        let output = context.run_ui(Default::default(), |ui| {
            assert_eq!(
                copy_snippet(ui.ctx(), "safe command".into(), ":check"),
                ":check"
            );
        });
        assert!(output.platform_output.commands.iter().any(|command| {
            matches!(command, eframe::egui::OutputCommand::CopyText(text) if text == "safe command")
        }));
    }

    #[test]
    fn empty_library_produces_an_empty_search_result() {
        assert!(top_ranked(Vec::new(), MAX_RESULTS).is_empty());
    }

    #[test]
    fn copy_only_mode_hides_clipboard_and_secret_templates() {
        for variable in ["clipboard", "secret"] {
            let expansion = ExpansionConfig {
                group: String::new(),
                id: ExpansionConfig::new_id(),
                trigger: format!(":{variable}"),
                replacement: format!("{{{{{variable}}}}}"),
                html: None,
                delivery: wayexpand_core::ExpansionDelivery::Insert,
                description: String::new(),
                tags: Vec::new(),
                category: String::new(),
                app_filter: Vec::new(),
                match_mode: MatchMode::Immediate,
                command: None,
                enabled: true,
                propagate_case: false,
                aliases: Vec::new(),
                output_file: None,
            };
            assert!(!picker_expansion_is_eligible(&expansion, false));
        }
    }

    #[test]
    fn picker_hides_app_scoped_snippets_from_manual_copy_paths() {
        let expansion = ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":production".into(),
            replacement: "restricted operational text".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: String::new(),
            tags: Vec::new(),
            category: String::new(),
            app_filter: vec!["app_id_exact:org.example.Terminal".into()],
            match_mode: MatchMode::Immediate,
            command: None,
            enabled: true,
            propagate_case: false,
            aliases: Vec::new(),
            output_file: None,
        };
        assert!(!picker_expansion_is_eligible(&expansion, false));
        assert!(picker_expansion_is_eligible(&expansion, true));
    }

    #[test]
    fn search_entry_caches_delivery_eligibility() {
        let expansion = ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":host".into(),
            replacement: "admin@host".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: "SSH prompt".into(),
            tags: Vec::new(),
            category: String::new(),
            app_filter: Vec::new(),
            match_mode: MatchMode::Immediate,
            command: None,
            enabled: true,
            propagate_case: false,
            aliases: Vec::new(),
            output_file: None,
        };

        assert!(SearchEntry::from_expansion(&expansion, false).eligible());

        let mut app_scoped = expansion;
        app_scoped
            .app_filter
            .push("app_id_exact:org.example.Terminal".into());
        assert!(!SearchEntry::from_expansion(&app_scoped, false).eligible());
        assert!(SearchEntry::from_expansion(&app_scoped, true).eligible());
    }

    #[test]
    fn app_scope_explains_each_supported_filter_kind() {
        let scope = format_app_scope(&[
            "app_id_exact:org.example.Editor".into(),
            "app_id_glob:org.example.*".into(),
            "title_contains:production".into(),
            "process_executable_exact:/usr/bin/konsole".into(),
            "process_name_exact:Konsole".into(),
            "unrecognized:value".into(),
        ]);

        assert_eq!(
            scope,
            "app ID org.example.editor; app ID matching org.example.*; window title containing \"production\"; process executable \"/usr/bin/konsole\"; mutable process name (lower assurance) \"konsole\"; configured filter \"unrecognized:value\""
        );
    }

    #[test]
    fn copy_only_mode_respects_verified_target_organization_policy() {
        let enforcing = wayexpand_core::OrganizationPolicy {
            safe_mode: true,
            require_verified_insert_target: true,
            ..wayexpand_core::OrganizationPolicy::default()
        };
        assert!(!clipboard_fallback_allowed_by_policy(&enforcing));

        let audit_only = wayexpand_core::OrganizationPolicy {
            safe_mode: false,
            require_verified_insert_target: true,
            ..wayexpand_core::OrganizationPolicy::default()
        };
        assert!(clipboard_fallback_allowed_by_policy(&audit_only));
    }

    #[test]
    fn copy_only_mode_respects_embedded_verified_target_policy() {
        let mut config = Config::parse(
            "[organization]\nsafe_mode = true\nrequire_verified_insert_target = true\n",
        )
        .unwrap();
        config
            .apply_administrator_policy(&wayexpand_core::OrganizationPolicy::default())
            .unwrap();

        assert!(!clipboard_fallback_allowed_by_policy(&config.organization));
    }

    #[test]
    fn copy_only_mode_respects_enforced_external_verified_target_policy() {
        let mut config = Config::parse("[organization]\nsafe_mode = false\n").unwrap();
        let enforced_policy = wayexpand_core::OrganizationPolicy {
            safe_mode: true,
            require_verified_insert_target: true,
            ..wayexpand_core::OrganizationPolicy::default()
        };
        config.apply_administrator_policy(&enforced_policy).unwrap();

        assert!(!clipboard_fallback_allowed_by_policy(&config.organization));
    }

    #[test]
    fn form_snippets_are_not_mistaken_for_direct_insert_entries() {
        let expansion = ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":form".into(),
            replacement: "Hello {{field:name}}".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: String::new(),
            tags: Vec::new(),
            category: String::new(),
            app_filter: Vec::new(),
            match_mode: MatchMode::Immediate,
            command: None,
            enabled: true,
            propagate_case: false,
            aliases: Vec::new(),
            output_file: None,
        };

        assert!(!picker_expansion_is_eligible(&expansion, false));
        assert!(!picker_expansion_is_eligible(&expansion, true));
    }

    #[test]
    fn quick_picker_forms_validate_preview_and_copy_only_the_rendered_values() {
        let config = Config::parse(
            r#"[[expansion]]
trigger = ":nginx"
replacement = "server_name {{field:host=example.com|required|validate=hostname}};"
"#,
        )
        .unwrap();
        let expansion = &config.expansion[0];
        assert_eq!(
            picker_availability_with_policy(expansion, false, true),
            Availability::NeedsInput
        );

        let mut form = picker_form(expansion).unwrap();
        let class = wayexpand_core::classify_clipboard_content(
            &expansion.replacement,
            &config.template_context(None).snippets,
            expansion.command.is_some(),
        );
        assert_eq!(
            render_picker_form(&config, &form).unwrap(),
            "server_name example.com;"
        );
        assert!(picker_copy_form_allowed(&config, &form, true, class));

        form.values
            .insert(form.fields[0].key.clone(), "api.example.org".into());
        assert_eq!(
            render_picker_form(&config, &form).unwrap(),
            "server_name api.example.org;"
        );
        assert!(picker_copy_form_allowed(&config, &form, true, class));

        form.values.insert(
            form.fields[0].key.clone(),
            "not a host; touch /tmp/x".into(),
        );
        assert!(render_picker_form(&config, &form).is_err());
        assert!(!picker_copy_form_allowed(&config, &form, true, class));
        assert!(!picker_copy_form_allowed(&config, &form, false, class));
    }

    #[test]
    fn quick_picker_form_copy_allows_safe_snippet_includes() {
        let config = Config::parse(
            r#"
[[expansion]]
trigger = "header"
replacement = "Server inventory"

[[expansion]]
trigger = ":form"
replacement = "{{snippet:header}}\nServer: {{field:hostname}}"
"#,
        )
        .unwrap();
        let expansion = config
            .expansion
            .iter()
            .find(|expansion| expansion.trigger == ":form")
            .unwrap();
        let form = picker_form(expansion).unwrap();
        let class = wayexpand_core::classify_clipboard_content(
            &expansion.replacement,
            &config.template_context(None).snippets,
            false,
        );

        assert!(wayexpand_core::classify_clipboard_content(
            &expansion.replacement,
            &config.template_context(None).snippets,
            false,
        )
        .is_safe_for_manual_export());
        assert!(picker_copy_form_allowed(&config, &form, true, class));
    }

    #[test]
    fn picker_forms_remain_blocked_by_app_scope_sensitive_variables_and_policy() {
        let config = Config::parse(
            r#"[[expansion]]
trigger = ":form"
replacement = "Hello {{field:name=friend}}"
app_filter = ["app_id_exact:org.example.Editor"]
"#,
        )
        .unwrap();
        assert_eq!(
            picker_availability_with_policy(&config.expansion[0], false, true),
            Availability::AppRestricted
        );

        let policy_blocked = Config::parse(
            r#"[[expansion]]
trigger = ":form"
replacement = "Hello {{field:name=friend}}"
"#,
        )
        .unwrap();
        assert_eq!(
            picker_availability_with_policy(&policy_blocked.expansion[0], false, false),
            Availability::PolicyRestricted
        );

        let secret = Config::parse(
            r#"[settings]
allow_clipboard = true

[[expansion]]
trigger = ":form"
replacement = "{{field:name=friend}} {{clipboard}}"
"#,
        )
        .unwrap();
        assert_eq!(
            picker_availability_with_policy(&secret.expansion[0], false, true),
            Availability::ReadsClipboard
        );
    }

    #[test]
    fn generated_file_templates_are_copyable_but_never_sent_to_the_target() {
        let config = Config::parse(
            r#"[[expansion]]
trigger = ":compose"
replacement = "services:\\n  web:\\n    image: nginx"
delivery = "generate_only"
output_file = "compose.yml"
"#,
        )
        .unwrap();
        let expansion = &config.expansion[0];
        assert_eq!(
            picker_availability_with_policy(expansion, true, true),
            Availability::Available
        );
        assert!(!expansion.is_keyboard_matchable());
        assert!(!picker_expansion_is_eligible(expansion, true));
    }

    #[test]
    fn command_entries_are_selectable_only_for_read_only_review() {
        let config = Config::parse(
            r#"[[expansion]]
trigger = ":diagnose"
replacement = ""
command = { program = "/usr/bin/systemctl", args = ["status", "nginx.service"] }
"#,
        )
        .unwrap();
        let entry = SearchEntry::from_expansion(&config.expansion[0], false);
        assert!(entry.selectable());
        assert!(!entry.eligible());
        assert_eq!(entry.availability, Availability::RunsCommand);
    }

    #[test]
    fn the_picker_closes_only_after_a_confirmed_delivery() {
        use wayexpand_core::{InsertDelivery, InsertFailure};
        assert_eq!(delivery_verdict(Some(InsertDelivery::Pending)), None);
        assert_eq!(
            delivery_verdict(Some(InsertDelivery::Delivered)),
            Some(Ok(()))
        );
        assert_eq!(
            delivery_verdict(Some(InsertDelivery::Uncertain)),
            Some(Err(PickerMessage::Uncertain))
        );
        assert_eq!(delivery_verdict(None), Some(Err(PickerMessage::LostTrack)));
        for failure in [
            InsertFailure::FocusChanged,
            InsertFailure::PolicyRefused,
            InsertFailure::InputArrived,
            InsertFailure::NoBackend,
            InsertFailure::Refused,
            InsertFailure::NotApplied,
            InsertFailure::Superseded,
        ] {
            assert_eq!(
                delivery_verdict(Some(InsertDelivery::Failed(failure))),
                Some(Err(PickerMessage::NotInserted(failure)))
            );
        }
    }

    #[test]
    fn ambiguous_insert_messages_have_a_distinct_uncertain_outcome() {
        use wayexpand_core::InsertFailure;
        for message in [
            PickerMessage::WorkerStopped,
            PickerMessage::CallFailed("connection lost".into()),
            PickerMessage::LostContact("connection lost".into()),
            PickerMessage::UnexpectedReply("unknown state".into()),
            PickerMessage::NotConfirmed(15),
            PickerMessage::LostTrack,
            PickerMessage::Uncertain,
        ] {
            assert!(message.delivery_uncertain(), "{message:?}");
        }
        for message in [
            PickerMessage::FocusNotReturned,
            PickerMessage::Refused("refused".into()),
            PickerMessage::OlderService,
            PickerMessage::NotInserted(InsertFailure::NotApplied),
        ] {
            assert!(!message.delivery_uncertain(), "{message:?}");
        }
    }

    #[test]
    fn every_picker_message_is_translated() {
        use crate::lang::{Language, Strings};
        use wayexpand_core::InsertFailure;
        let mut messages = vec![
            PickerMessage::FocusUnknown,
            PickerMessage::WorkerStartFailed("x".into()),
            PickerMessage::WorkerStopped,
            PickerMessage::RenderFailed("x".into()),
            PickerMessage::CopyNotAllowedByPolicy,
            PickerMessage::CopyNotAllowedForSnippet,
            PickerMessage::SnippetGone,
            PickerMessage::OlderService,
            PickerMessage::CallFailed("x".into()),
            PickerMessage::Refused("x".into()),
            PickerMessage::FocusNotReturned,
            PickerMessage::LostContact("x".into()),
            PickerMessage::UnexpectedReply("x".into()),
            PickerMessage::NotConfirmed(15),
            PickerMessage::LostTrack,
            PickerMessage::Uncertain,
        ];
        messages.extend(
            [
                InsertFailure::FocusChanged,
                InsertFailure::PolicyRefused,
                InsertFailure::InputArrived,
                InsertFailure::NoBackend,
                InsertFailure::Refused,
                InsertFailure::NotApplied,
                InsertFailure::Superseded,
            ]
            .map(PickerMessage::NotInserted),
        );
        let english = Strings::new(Language::English);
        for message in &messages {
            let en = english.picker_message(message);
            assert!(!en.is_empty(), "{message:?}");
            for language in [Language::German, Language::Indonesian] {
                let other = Strings::new(language).picker_message(message);
                assert_ne!(other, en, "{message:?} is not translated");
            }
        }
        // Commands stay commands in every language.
        for language in [Language::English, Language::German, Language::Indonesian] {
            assert!(Strings::new(language)
                .picker_message(&PickerMessage::OlderService)
                .contains("wayexpand service restart --yes"));
            assert!(!Strings::new(language)
                .picker_insert_delivered_detail()
                .is_empty());
            assert!(!Strings::new(language).picker_done().is_empty());
        }
    }

    mod insert_handoff {
        use super::super::{
            wait_for_focus_and_insert, FocusTarget, InsertHandoff, InsertOutcome, InsertTiming,
            PickerApp, PickerDaemon, PickerMessage,
        };
        use std::sync::{Arc, Mutex};
        use std::time::Duration;

        const TIMING: InsertTiming = InsertTiming {
            focus_timeout: Duration::from_secs(5),
            focus_poll: Duration::from_millis(1),
            delivery_timeout: Duration::from_secs(5),
            delivery_poll: Duration::from_millis(1),
        };

        fn target(generation: u64) -> FocusTarget {
            FocusTarget {
                generation,
                token: "abcd".into(),
            }
        }

        /// Focus returns once `focus_returned` is set; records every insert.
        struct FakeDaemon {
            focus_returned: Arc<Mutex<bool>>,
            inserts: Arc<Mutex<Vec<String>>>,
            insert_reply: String,
            result_reply: String,
        }

        impl FakeDaemon {
            fn new(insert_reply: &str, result_reply: &str) -> Self {
                Self {
                    focus_returned: Arc::new(Mutex::new(false)),
                    inserts: Arc::new(Mutex::new(Vec::new())),
                    insert_reply: insert_reply.into(),
                    result_reply: result_reply.into(),
                }
            }
        }

        fn picker_app() -> PickerApp {
            let path = wayexpand_core::short_temp_dir().join(format!(
                "wayexpand-picker-delivered-{}.toml",
                std::process::id()
            ));
            std::fs::write(
                &path,
                "[[expansion]]\ntrigger = ';sig'\nreplacement = 'x'\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            let loaded = wayexpand_core::Config::load_versioned(&path).unwrap();
            let _ = std::fs::remove_file(path);
            PickerApp::new(
                loaded.config,
                loaded.revision,
                crate::lang::Language::English,
                crate::colorpack::ColorPack::Default,
                true,
                true,
                true,
                Some(target(1)),
            )
        }

        #[test]
        fn confirmed_delivery_is_kept_as_a_visible_outcome() {
            use super::super::InsertState;
            let mut app = picker_app();
            let (sender, receiver) = std::sync::mpsc::channel();
            sender.send(InsertOutcome::OutputAcknowledged).unwrap();
            app.insert_state = InsertState::Waiting {
                trigger: ";sig".into(),
                text: String::new(),
                receiver,
                handoff: InsertHandoff::new(),
                cancel_refused: false,
            };

            app.poll_insert(&eframe::egui::Context::default());

            assert!(matches!(
                &app.insert_state,
                InsertState::Delivered { trigger } if trigger == ";sig"
            ));
            let detail = app.strings.picker_insert_delivered_detail();
            assert!(detail.contains("backend confirmed"));
            assert!(detail.contains("confirm the text appeared"));
        }

        impl PickerDaemon for FakeDaemon {
            fn focus(&mut self) -> Option<FocusTarget> {
                Some(target(if *self.focus_returned.lock().unwrap() {
                    2
                } else {
                    1
                }))
            }
            fn insert_tracked(
                &mut self,
                _target: &FocusTarget,
                trigger: &str,
            ) -> Result<String, String> {
                self.inserts.lock().unwrap().push(trigger.into());
                Ok(self.insert_reply.clone())
            }
            fn insert_result(&mut self, _id: u64) -> Result<String, String> {
                Ok(self.result_reply.clone())
            }
        }

        #[test]
        fn cancelling_before_focus_returns_sends_nothing() {
            let mut daemon = FakeDaemon::new("insert scheduled id=1\n", "");
            let inserts = Arc::clone(&daemon.inserts);
            let focus_returned = Arc::clone(&daemon.focus_returned);
            let handoff = InsertHandoff::new();
            let worker_handoff = handoff.clone();
            let worker = std::thread::spawn(move || {
                wait_for_focus_and_insert(&mut daemon, &target(1), ";sig", &worker_handoff, TIMING)
            });
            std::thread::sleep(Duration::from_millis(20));
            assert!(handoff.cancel(), "nothing was sent yet");
            // Closing the picker returns focus to the original window, which
            // is exactly when the old worker would have inserted.
            *focus_returned.lock().unwrap() = true;
            assert_eq!(worker.join().unwrap(), InsertOutcome::Cancelled);
            assert!(inserts.lock().unwrap().is_empty());
        }

        #[test]
        fn a_cancel_after_the_daemon_has_the_insert_is_refused() {
            let mut daemon = FakeDaemon::new(
                "insert scheduled id=1\n",
                &wayexpand_core::InsertDelivery::Delivered.response_line(1),
            );
            *daemon.focus_returned.lock().unwrap() = true;
            let inserts = Arc::clone(&daemon.inserts);
            let handoff = InsertHandoff::new();
            let outcome =
                wait_for_focus_and_insert(&mut daemon, &target(1), ";sig", &handoff, TIMING);
            assert_eq!(outcome, InsertOutcome::OutputAcknowledged);
            assert_eq!(*inserts.lock().unwrap(), [";sig"]);
            assert!(!handoff.cancel(), "the insert was already sent");
        }

        #[test]
        fn closing_the_window_cancels_or_waits_for_the_result() {
            use super::super::{CloseDecision, HandoffState, InsertState};
            let loaded = wayexpand_core::Config::parse(
                "[[expansion]]\ntrigger = ';sig'\nreplacement = 'x'\n",
            )
            .unwrap();
            let mut app = PickerApp::new(
                loaded,
                wayexpand_core::Config::load_versioned(&{
                    let path = wayexpand_core::short_temp_dir().join(format!(
                        "wayexpand-picker-close-{}.toml",
                        std::process::id()
                    ));
                    std::fs::write(&path, "").unwrap();
                    std::fs::set_permissions(
                        &path,
                        std::os::unix::fs::PermissionsExt::from_mode(0o600),
                    )
                    .unwrap();
                    path
                })
                .unwrap()
                .revision,
                crate::lang::Language::English,
                crate::colorpack::ColorPack::Default,
                true,
                true,
                true,
                Some(target(1)),
            );
            let waiting = |handoff: InsertHandoff| InsertState::Waiting {
                trigger: ";sig".into(),
                text: String::new(),
                receiver: std::sync::mpsc::channel().1,
                handoff,
                cancel_refused: false,
            };

            // Not sent yet: closing cancels it.
            let handoff = InsertHandoff::new();
            app.insert_state = waiting(handoff.clone());
            assert_eq!(app.close_requested(), CloseDecision::Close);
            assert_eq!(handoff.state(), HandoffState::Cancelled);

            // Already sent: the picker stays to show what happens.
            let handoff = InsertHandoff::new();
            assert!(handoff.begin_submit());
            app.insert_state = waiting(handoff);
            assert_eq!(app.close_requested(), CloseDecision::KeepOpen);
            assert!(matches!(
                app.insert_state,
                InsertState::Waiting {
                    cancel_refused: true,
                    ..
                }
            ));

            // Nothing pending: close.
            app.insert_state = InsertState::Ready;
            assert_eq!(app.close_requested(), CloseDecision::Close);
        }

        #[test]
        fn exactly_one_side_wins_the_handoff() {
            let handoff = InsertHandoff::new();
            assert!(handoff.cancel());
            assert!(!handoff.begin_submit(), "a cancelled insert is never sent");
            let handoff = InsertHandoff::new();
            assert!(handoff.begin_submit());
            assert!(!handoff.cancel());
        }

        #[test]
        fn an_older_daemon_is_never_reported_as_a_success() {
            let mut daemon = FakeDaemon::new("unknown command; expected status\n", "");
            *daemon.focus_returned.lock().unwrap() = true;
            let inserts = Arc::clone(&daemon.inserts);
            let outcome = wait_for_focus_and_insert(
                &mut daemon,
                &target(1),
                ";sig",
                &InsertHandoff::new(),
                TIMING,
            );
            assert_eq!(
                outcome,
                InsertOutcome::Failed(PickerMessage::OlderService),
                "an unconfirmable insert must not close the picker"
            );
            // Only the tracked request was sent; no untracked fallback.
            assert_eq!(inserts.lock().unwrap().len(), 1);
        }

        #[test]
        fn copy_instead_applies_the_copy_only_rules() {
            let path = wayexpand_core::short_temp_dir().join(format!(
                "wayexpand-picker-copy-rules-{}.toml",
                std::process::id()
            ));
            std::fs::write(
                &path,
                "[settings]\nallow_clipboard = true\n\n\
                 [[expansion]]\ntrigger = ';plain'\nreplacement = 'plain text'\n\n\
                 [[expansion]]\ntrigger = ';scoped'\nreplacement = 'scoped text'\n\
                 app_filter = ['org.example.Editor']\n\n\
                 [[expansion]]\ntrigger = ';clip'\nreplacement = 'from {{clipboard}}'\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            let loaded = wayexpand_core::Config::load_versioned(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            let app = PickerApp::new(
                loaded.config,
                loaded.revision,
                crate::lang::Language::English,
                crate::colorpack::ColorPack::Default,
                true,
                true,
                true,
                Some(target(1)),
            );
            assert_eq!(app.fallback_copy_blocked(";plain"), None);
            assert_eq!(app.fallback_copy_text(";plain", "").unwrap(), "plain text");
            for trigger in [";scoped", ";clip"] {
                assert!(app.fallback_copy_blocked(trigger).is_some(), "{trigger}");
                assert!(app.fallback_copy_text(trigger, "").is_err(), "{trigger}");
                assert!(
                    app.fallback_copy_text(trigger, "pre-rendered").is_err(),
                    "{trigger}: rendered text does not bypass the rules"
                );
            }
        }

        /// A snippet in a switched-off group is hidden from the picker and
        /// cannot be copied, like a disabled one.
        #[test]
        fn snippets_in_a_switched_off_group_are_hidden_and_not_copyable() {
            let directory = tempfile::tempdir().unwrap();
            // The loader refuses a group-writable parent; don't depend on
            // the umask the tests run under.
            std::fs::set_permissions(
                directory.path(),
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            )
            .unwrap();
            let path = directory.path().join("expansions.toml");
            std::fs::write(
                &path,
                "[settings]\nallow_clipboard = true\ndisabled_groups = ['work']\n\n\
                 [[expansion]]\ntrigger = ';plain'\nreplacement = 'plain text'\n\n\
                 [[expansion]]\ntrigger = ';work'\nreplacement = 'work text'\ngroup = 'work'\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            let loaded = wayexpand_core::Config::load_versioned(&path).unwrap();
            let app = PickerApp::new(
                loaded.config,
                loaded.revision,
                crate::lang::Language::English,
                crate::colorpack::ColorPack::Default,
                true,
                true,
                true,
                Some(target(1)),
            );
            assert_eq!(
                app.search_index[0].availability,
                super::super::Availability::Available
            );
            assert_eq!(
                app.search_index[1].availability,
                super::super::Availability::Hidden
            );
            assert_eq!(app.fallback_copy_blocked(";plain"), None);
            assert!(app.fallback_copy_blocked(";work").is_some());
            assert!(app.fallback_copy_text(";work", "").is_err());
        }
    }

    mod availability {
        use super::super::{picker_availability, Availability, PickerApp};

        #[test]
        fn pristine_quick_insert_detects_missing_config_without_following_links() {
            let directory = tempfile::tempdir().unwrap();
            let config = directory.path().join("expansions.toml");
            assert!(super::super::primary_config_is_missing(&config).unwrap());

            std::os::unix::fs::symlink(directory.path().join("missing-target"), &config).unwrap();
            assert!(!super::super::primary_config_is_missing(&config).unwrap());
        }

        #[test]
        fn a_library_the_daemon_serves_alone_gets_no_layer_snippets() {
            // Not the default library (as with `WAYEXPAND_CONFIG`): the
            // daemon serves this file alone, so the picker must not offer
            // whatever the standard layers on this machine hold.
            let directory = tempfile::tempdir().unwrap();
            // The loader refuses a group-writable parent (umask 002).
            std::fs::set_permissions(
                directory.path(),
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            )
            .unwrap();
            let path = directory.path().join("explicit.toml");
            std::fs::write(
                &path,
                "[[expansion]]\ntrigger = ';only'\nreplacement = 'From this file'\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            assert!(!wayexpand_core::serves_standard_layers(&path));
            let (config, _) = super::super::load_picker_config(
                &path,
                &wayexpand_core::OrganizationPolicy::default(),
            )
            .unwrap();
            let triggers: Vec<_> = config
                .expansion
                .iter()
                .map(|expansion| expansion.trigger.as_str())
                .collect();
            assert_eq!(triggers, [";only"]);
        }

        #[test]
        fn picker_effective_library_includes_fleet_snippets_and_keeps_user_policy() {
            let directory = tempfile::tempdir().unwrap();
            std::fs::set_permissions(
                directory.path(),
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            )
            .unwrap();
            let layer = directory.path().join("operations.toml");
            std::fs::write(
                &layer,
                "[[expansion]]\ntrigger = ';fleetcheck'\nreplacement = 'Fleet snippet'\n",
            )
            .unwrap();
            std::fs::set_permissions(&layer, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            let fleet = wayexpand_core::FleetConfig::load_layers(vec![(
                wayexpand_core::Layer::User,
                directory.path().to_path_buf(),
            )])
            .unwrap();
            let user_policy = wayexpand_core::OrganizationPolicy {
                safe_mode: true,
                require_verified_insert_target: true,
                ..wayexpand_core::OrganizationPolicy::default()
            };

            let config = super::super::picker_config_from_fleet(
                fleet,
                user_policy,
                &wayexpand_core::OrganizationPolicy::default(),
            )
            .unwrap();

            assert!(config
                .expansion
                .iter()
                .any(|expansion| expansion.trigger == ";fleetcheck"));
            assert!(config.organization.safe_mode);
            assert!(!super::super::clipboard_fallback_allowed_by_policy(
                &config.organization
            ));
        }

        fn picker(toml: &str, safe_direct_insert: bool) -> PickerApp {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let path = wayexpand_core::short_temp_dir().join(format!(
                "wayexpand-picker-availability-{}-{}.toml",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::write(&path, toml).unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            let loaded = wayexpand_core::Config::load_versioned(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            PickerApp::new(
                loaded.config,
                loaded.revision,
                crate::lang::Language::English,
                crate::colorpack::ColorPack::Default,
                true,
                safe_direct_insert,
                true,
                None,
            )
        }

        #[test]
        fn command_preview_uses_the_command_review_message_before_clipboard_policy() {
            let mut app = picker(
                "[[expansion]]\ntrigger = ':diagnose'\nreplacement = ''\ncommand = { program = '/usr/bin/true' }\n",
                false,
            );
            app.config.organization.require_verified_insert_target = true;
            assert_eq!(app.preview_at(0), app.strings.picker_review_no_execution());
        }

        const LIBRARY: &str =
            "[[expansion]]\ntrigger = ';form'\nreplacement = 'Hi {{field:name}}'\n\n\
             [[expansion]]\ntrigger = ';cmd'\nreplacement = ''\n\
             [expansion.command]\nprogram = '/usr/bin/true'\n\n\
             [[expansion]]\ntrigger = ';scoped'\nreplacement = 'scoped'\n\
             app_filter = ['org.example.Editor']\n\n\
             [[expansion]]\ntrigger = ';off'\nreplacement = 'off'\nenabled = false\n\n\
             [[expansion]]\ntrigger = ';sig'\nreplacement = 'Best regards'\n";

        #[test]
        fn copy_only_instance_request_disables_direct_insert_and_reindexes_scopes() {
            let mut app = picker(LIBRARY, true);
            app.target_focus = Some(super::super::FocusTarget {
                generation: 1,
                token: "window-token".into(),
            });
            assert!(app.safe_direct_insert);
            assert!(app
                .search_index
                .iter()
                .find(|entry| entry.trigger == ";scoped")
                .is_some_and(|entry| entry.selectable()));

            assert!(app.apply_instance_request(super::super::PickerRequest::CopyOnly));

            assert!(!app.safe_direct_insert);
            assert!(app.target_focus.is_none());
            assert!(app
                .search_index
                .iter()
                .find(|entry| entry.trigger == ";scoped")
                .is_some_and(|entry| !entry.selectable()));

            let mut policy_blocked = picker(LIBRARY, true);
            policy_blocked.clipboard_fallback_allowed = false;
            assert!(!policy_blocked.apply_instance_request(super::super::PickerRequest::CopyOnly));
            assert!(policy_blocked.safe_direct_insert);
        }

        #[test]
        fn copy_only_refresh_uses_the_latest_saved_library() {
            let path = wayexpand_core::short_temp_dir().join(format!(
                "wayexpand-picker-copy-refresh-{}-{}.toml",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::write(
                &path,
                "[[expansion]]\ntrigger = ';old'\nreplacement = 'Old library'\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            let loaded = wayexpand_core::Config::load_versioned(&path).unwrap();
            let mut app = PickerApp::new(
                loaded.config,
                loaded.revision,
                crate::lang::Language::English,
                crate::colorpack::ColorPack::Default,
                true,
                true,
                true,
                Some(super::super::FocusTarget {
                    generation: 1,
                    token: "old-target".into(),
                }),
            );
            app.config_path = Some(path.clone());

            std::fs::write(
                &path,
                "[[expansion]]\ntrigger = ';new'\nreplacement = 'New library'\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            assert!(app.apply_copy_only_request_with_policy(
                &wayexpand_core::OrganizationPolicy::default(),
            ));

            assert!(app
                .config
                .expansion
                .iter()
                .any(|expansion| expansion.trigger == ";new"));
            assert!(!app.safe_direct_insert);
            assert!(app.target_focus.is_none());
            assert!(app.search_index.iter().any(|entry| entry.trigger == ";new"));
            assert!(!app.search_index.iter().any(|entry| entry.trigger == ";old"));
            let _ = std::fs::remove_file(path);
        }

        #[test]
        fn focus_request_refreshes_the_latest_saved_library_and_policy() {
            let path = wayexpand_core::short_temp_dir().join(format!(
                "wayexpand-picker-focus-refresh-{}-{}.toml",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::write(
                &path,
                "[[expansion]]\ntrigger = ';old'\nreplacement = 'Old library'\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            let loaded = wayexpand_core::Config::load_versioned(&path).unwrap();
            let mut app = PickerApp::new(
                loaded.config,
                loaded.revision,
                crate::lang::Language::English,
                crate::colorpack::ColorPack::Default,
                true,
                true,
                true,
                Some(super::super::FocusTarget {
                    generation: 1,
                    token: "current-target".into(),
                }),
            );
            app.config_path = Some(path.clone());

            std::fs::write(
                &path,
                "[organization]\nsafe_mode = true\nrequire_verified_insert_target = true\n\
                 [[expansion]]\ntrigger = ';new'\nreplacement = 'New library'\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();

            assert!(app.apply_instance_request(super::super::PickerRequest::Focus));

            assert!(app
                .config
                .expansion
                .iter()
                .any(|item| item.trigger == ";new"));
            assert!(!app
                .config
                .expansion
                .iter()
                .any(|item| item.trigger == ";old"));
            assert!(!app.clipboard_fallback_allowed);
            assert!(app.safe_direct_insert);
            assert!(app.target_focus.is_some());
            assert!(app.search_index.iter().any(|entry| entry.trigger == ";new"));
            assert!(!app.search_index.iter().any(|entry| entry.trigger == ";old"));
            let _ = std::fs::remove_file(path);
        }

        #[test]
        fn copy_only_refresh_enforces_the_latest_clipboard_policy() {
            let path = wayexpand_core::short_temp_dir().join(format!(
                "wayexpand-picker-policy-refresh-{}-{}.toml",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::write(
                &path,
                "[[expansion]]\ntrigger = ';sig'\nreplacement = 'Signature'\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
            let loaded = wayexpand_core::Config::load_versioned(&path).unwrap();
            let mut app = PickerApp::new(
                loaded.config,
                loaded.revision,
                crate::lang::Language::English,
                crate::colorpack::ColorPack::Default,
                true,
                true,
                true,
                Some(super::super::FocusTarget {
                    generation: 1,
                    token: "old-target".into(),
                }),
            );
            app.config_path = Some(path.clone());

            std::fs::write(
                &path,
                "[organization]\nsafe_mode = true\nrequire_verified_insert_target = true\n\
                 [[expansion]]\ntrigger = ';sig'\nreplacement = 'Signature'\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();

            assert!(!app.apply_copy_only_request_with_policy(
                &wayexpand_core::OrganizationPolicy::default(),
            ));
            assert!(!app.clipboard_fallback_allowed);
            assert!(app.target_focus.is_some());
            let _ = std::fs::remove_file(path);
        }

        #[test]
        fn picker_lists_actionable_workflows_and_explains_blocked_entries() {
            let mut app = picker(LIBRARY, false);
            app.refresh_results();
            let listed: Vec<&str> = app
                .result_indices
                .iter()
                .map(|index| app.config.expansion[*index].trigger.as_str())
                .collect();
            assert!(listed.contains(&";sig"), "{listed:?}");
            assert!(!listed.contains(&";off"), "turned-off snippets stay out");
            for trigger in [";form", ";cmd", ";scoped"] {
                assert!(listed.contains(&trigger), "{trigger} is listed: {listed:?}");
            }
            for index in &app.result_indices {
                let availability = app.search_index[*index].availability;
                let reason = app.strings.picker_unavailable_reason(availability);
                assert_eq!(
                    reason.is_some(),
                    matches!(
                        availability,
                        Availability::AppRestricted
                            | Availability::ReadsClipboard
                            | Availability::InvalidTemplate
                            | Availability::PolicyRestricted
                    ),
                    "{availability:?}"
                );
            }
        }

        #[test]
        fn clock_preview_changes_do_not_evict_static_previews() {
            let mut app = picker(
                "[[expansion]]\ntrigger = ':static'\nreplacement = 'Fixed text'\n\n\
                 [[expansion]]\ntrigger = ':date'\nreplacement = '{{date}}'\n\n\
                 [[expansion]]\ntrigger = ':date-parent'\nreplacement = '{{snippet::date}}'\n",
                false,
            );
            app.template_context.unix_timestamp = 1_700_000_000;
            app.last_preview_context_refresh = std::time::Instant::now();
            let static_before = app.preview_at(0);
            let date_before = app.preview_at(1);
            let included_date_before = app.preview_at(2);
            assert_eq!(app.preview_cache.len(), 3);

            app.template_context.unix_timestamp += 86_400;
            app.last_preview_context_refresh = std::time::Instant::now();
            let date_after = app.preview_at(1);
            let included_date_after = app.preview_at(2);
            assert_ne!(date_before, date_after);
            assert_ne!(included_date_before, included_date_after);
            assert_eq!(app.preview_at(0), static_before);
            assert_eq!(app.preview_cache.len(), 3);
        }

        #[test]
        fn environment_dependent_previews_are_not_persistently_cached() {
            let mut app = picker(
                "[settings]\ntemplate_env = ['HOME']\n\n\
                 [[expansion]]\ntrigger = ':env'\nreplacement = '{{env:HOME}}'\n",
                false,
            );
            let id = app.config.expansion[0].id.clone();
            let _ = app.preview_at(0);
            assert!(!app.preview_cache.contains_key(&id));
        }

        #[test]
        fn generated_and_choice_previews_are_not_persistently_cached() {
            for template in [
                "{{secret}}",
                "{{uuid}}",
                "{{uuid:incident}}",
                "{{random:digits:6}}",
                "{{choice:region}}",
            ] {
                assert!(
                    super::super::preview_dependencies(template).uncached,
                    "dynamic template {template:?} must not be persistently cached"
                );
            }
            let included = std::collections::HashMap::from([(
                ":generated".to_owned(),
                std::sync::Arc::<str>::from("{{uuid}}"),
            )]);
            assert!(
                super::super::preview_dependencies_with_snippets(
                    "{{snippet::generated}}",
                    &included,
                )
                .uncached,
                "included generated values must not be persistently cached"
            );
            let included_secret = std::collections::HashMap::from([(
                ":secret".to_owned(),
                std::sync::Arc::<str>::from("{{secret}}"),
            )]);
            assert!(
                super::super::preview_dependencies_with_snippets(
                    "{{snippet::secret}}",
                    &included_secret,
                )
                .uncached,
                "included secret values must not be persistently cached"
            );
            let included_form = std::collections::HashMap::from([(
                ":form".to_owned(),
                std::sync::Arc::<str>::from("{{field:token}}"),
            )]);
            assert!(
                super::super::preview_dependencies_with_snippets(
                    "{{snippet::form}}",
                    &included_form,
                )
                .uncached,
                "included form values must not be persistently cached"
            );
            let deep_includes = (0..9)
                .map(|index| {
                    let replacement = if index == 8 {
                        "{{date}}".to_owned()
                    } else {
                        format!("{{{{snippet:step{}}}}}", index + 1)
                    };
                    (
                        format!("step{index}"),
                        std::sync::Arc::<str>::from(replacement),
                    )
                })
                .collect();
            assert!(
                super::super::preview_dependencies_with_snippets(
                    "{{snippet:step0}}",
                    &deep_includes,
                )
                .uncached,
                "includes beyond the renderer's depth limit are not cacheable"
            );

            let mut app = picker(
                "[[expansion]]\ntrigger = ':uuid'\nreplacement = '{{uuid}}'\n",
                false,
            );
            let id = app.config.expansion[0].id.clone();
            let first = app.preview_at(0);
            let second = app.preview_at(0);
            assert_ne!(first, second, "UUID preview should be rendered again");
            assert!(!app.preview_cache.contains_key(&id));

            let mut form_app = picker(
                "[[expansion]]\ntrigger = ':form'\nreplacement = '{{field:token}}'\n",
                true,
            );
            let form_id = form_app.config.expansion[0].id.clone();
            let _ = form_app.preview_at(0);
            assert!(
                !form_app.preview_cache.contains_key(&form_id),
                "rendered form previews must not remain in the cache"
            );
        }

        #[test]
        fn extending_a_query_filters_cached_candidates_without_changing_results() {
            let mut incremental = picker(LIBRARY, false);
            incremental.query = ";s".into();
            incremental.refresh_results();
            let candidates_after_first_query = incremental.candidate_indices.len();
            assert!(candidates_after_first_query > 1);

            incremental.query = ";si".into();
            incremental.refresh_results();
            assert!(incremental.candidate_indices.len() < candidates_after_first_query);

            let mut full_scan = picker(LIBRARY, false);
            full_scan.query = ";si".into();
            full_scan.refresh_results();
            assert_eq!(incremental.result_indices, full_scan.result_indices);
        }

        #[test]
        fn arrow_keys_skip_rows_that_cannot_be_used() {
            use super::super::{step_to_usable, Step};
            //            0      1      2     3      4
            let rows = [false, true, false, false, true];
            assert_eq!(step_to_usable(&rows, 1, Step::Down), 4);
            assert_eq!(step_to_usable(&rows, 4, Step::Up), 1);
            // No usable row further on: stay.
            assert_eq!(step_to_usable(&rows, 4, Step::Down), 4);
            assert_eq!(step_to_usable(&rows, 1, Step::Up), 1);
            // Landing on an unusable row moves to the nearest usable one,
            // preferring below.
            assert_eq!(step_to_usable(&rows, 0, Step::Settle), 1);
            assert_eq!(step_to_usable(&rows, 2, Step::Settle), 4);
            assert_eq!(step_to_usable(&[true, false], 1, Step::Settle), 0);
            assert_eq!(step_to_usable(&[false, false], 0, Step::Settle), 0);
        }

        #[test]
        fn unusable_snippets_can_be_hidden() {
            let mut app = picker(LIBRARY, false);
            app.show_unavailable = false;
            app.refresh_results();
            let listed: Vec<&str> = app
                .result_indices
                .iter()
                .map(|index| app.config.expansion[*index].trigger.as_str())
                .collect();
            assert_eq!(listed, [";form", ";cmd", ";sig"]);
        }

        #[test]
        fn the_reason_depends_on_how_the_picker_delivers() {
            let copy_only = picker(LIBRARY, false);
            let direct = picker(LIBRARY, true);
            let scoped = |app: &PickerApp| {
                let index = app
                    .config
                    .expansion
                    .iter()
                    .position(|expansion| expansion.trigger == ";scoped")
                    .unwrap();
                picker_availability(&app.config.expansion[index], app.safe_direct_insert)
            };
            assert_eq!(scoped(&copy_only), Availability::AppRestricted);
            assert_eq!(scoped(&direct), Availability::Available);
        }
    }

    #[test]
    fn picker_readiness_types_only_with_atomic_replace_and_exact_identity() {
        use super::{picker_readiness, CopyReason as R, PickerPolicy, PickerReadiness as P};
        let open = PickerPolicy {
            clipboard_allowed: true,
            focus_withheld: false,
        };
        let both = "running\ninject_atomic_replace=true\nwindow_identity_exact=true\n";
        assert_eq!(picker_readiness(Some(both), open), P::TypesDirectly);
        assert_eq!(picker_readiness(None, open), P::Copies(R::ServiceOff));
        assert_eq!(
            picker_readiness(
                Some("inject_atomic_replace=false\nwindow_identity_exact=true\n"),
                open
            ),
            P::Copies(R::NotAtomic)
        );
        assert_eq!(
            picker_readiness(Some("inject_atomic_replace=true\n"), open),
            P::Copies(R::NoWindowIdentity)
        );
        // A prefix of another field must not count.
        assert_eq!(
            picker_readiness(
                Some("inject_atomic_replace_x=true\nwindow_identity_exact=true\n"),
                open
            ),
            P::Copies(R::NotAtomic)
        );
        let withheld = PickerPolicy {
            focus_withheld: true,
            ..open
        };
        assert_eq!(
            picker_readiness(Some(both), withheld),
            P::Copies(R::NoWindowIdentity)
        );
        let strict = PickerPolicy {
            clipboard_allowed: false,
            focus_withheld: false,
        };
        assert_eq!(picker_readiness(Some(both), strict), P::TypesDirectly);
        assert_eq!(
            picker_readiness(None, strict),
            P::Unavailable(R::ServiceOff)
        );
    }

    #[test]
    fn picker_policy_merges_like_the_configuration_loader() {
        use super::PickerPolicy;
        use wayexpand_core::OrganizationPolicy;
        let open = OrganizationPolicy::default();
        assert_eq!(
            PickerPolicy::merge(&open, Some(&open)),
            PickerPolicy {
                clipboard_allowed: true,
                focus_withheld: false
            }
        );
        // No readable administrator policy: the picker refuses to start.
        assert!(!PickerPolicy::merge(&open, None).clipboard_allowed);
        // A control-socket-only administrator policy tightens the user's
        // safe-mode policy. Outside safe mode the user's policy is audit
        // only and enforces neither setting; the picker does the same.
        let admin = OrganizationPolicy {
            require_verified_insert_target: true,
            disable_control_socket_mutations: true,
            ..OrganizationPolicy::default()
        };
        assert!(!admin.governs_expansion());
        let safe = OrganizationPolicy {
            safe_mode: true,
            ..OrganizationPolicy::default()
        };
        let merged = PickerPolicy::merge(&safe, Some(&admin));
        assert!(!merged.clipboard_allowed);
        assert!(merged.focus_withheld);
        assert!(PickerPolicy::merge(&open, Some(&admin)).clipboard_allowed);
        // The user's own stricter setting survives a permissive administrator.
        let user = OrganizationPolicy {
            require_verified_insert_target: true,
            ..safe.clone()
        };
        assert!(!PickerPolicy::merge(&user, Some(&open)).clipboard_allowed);
        // An administrator policy that governs expansion replaces the user's.
        let governing = OrganizationPolicy {
            safe_mode: true,
            require_verified_insert_target: true,
            ..OrganizationPolicy::default()
        };
        assert!(governing.governs_expansion());
        assert!(!PickerPolicy::merge(&open, Some(&governing)).clipboard_allowed);
    }
}
