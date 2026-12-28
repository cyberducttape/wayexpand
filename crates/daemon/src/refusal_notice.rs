//! Desktop notification when the output route refuses a snippet.
//!
//! A snippet the route cannot type here (too long, a character the layout
//! lacks, a cursor move it cannot make) is refused before anything is typed,
//! so the trigger simply stays. Without a notice that looks like WayExpand
//! ignored it. The notification names only the reason, never the trigger or
//! the text, because notifications are often visible while screen sharing
//! and are kept in history. It offers one action, "Copy snippet": only when
//! that is pressed is the text put on the clipboard, for the user to paste.
//! Nothing is pasted automatically.
//!
//! All D-Bus work happens on worker threads; the reactor only hands over the
//! reason and text with a non-blocking send.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tracing::{debug, warn};
use wayexpand_core::{
    clipboard_action_allowed, ClipboardAction, ClipboardContentClass, OrganizationPolicy,
    RouteLimit,
};
use zbus::blocking::{connection::Builder, Connection, Proxy};
use zbus::zvariant::Value;
use zeroize::Zeroizing;

const DESTINATION: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const INTERFACE: &str = "org.freedesktop.Notifications";
/// Action IDs carry the recovery item they copy: `copy:<item>` and
/// `copy-trigger:<item>`, so a click can only ever copy the item its
/// notification was shown for.
const COPY_ACTION: &str = "copy";
const COPY_TRIGGER_ACTION: &str = "copy-trigger";
/// How many shown notifications are remembered for their actions.
const SHOWN_NOTICES: usize = 16;
/// How long the notifier waits for a notice before checking again.
const NOTIFIER_IDLE: Duration = Duration::from_secs(120);
/// How long a `wayexpand recovery copy-*` request waits for the clipboard
/// to confirm, within the control client's own timeout.
const CONTROL_COPY_WAIT: Duration = Duration::from_millis(1500);
const DBUS_TIMEOUT: Duration = Duration::from_secs(2);
const COPY_RESULT_REPORT_TIMEOUT: Duration = Duration::from_secs(5);
const COPY_RESULT_QUEUE_CAPACITY: usize = 16;

/// Why the route refused a snippet, as the notification explains it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    TooLong,
    Character,
    CursorMove,
    LayoutUnsettled,
    TooSlow,
    /// A newline or tab this route does not type: a synthesized Enter in a
    /// terminal could run a command.
    LineBreak,
    /// Output stopped after it started: the trigger may already be erased
    /// and the snippet missing or incomplete. Unlike every other reason,
    /// the text field may have changed.
    Interrupted,
}

impl Reason {
    /// Stable name for `wayexpand recovery status`.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::TooLong => "too-long",
            Self::Character => "character",
            Self::CursorMove => "cursor-move",
            Self::LayoutUnsettled => "layout-unsettled",
            Self::TooSlow => "too-slow",
            Self::LineBreak => "line-break",
            Self::Interrupted => "interrupted",
        }
    }

    pub(crate) fn from_route_limit(limit: RouteLimit) -> Self {
        match limit {
            RouteLimit::Unicode { .. } => Self::Character,
            RouteLimit::TooLong { .. } => Self::TooLong,
            RouteLimit::CursorMove => Self::CursorMove,
        }
    }

    /// Map a backend refusal category (see `backend_refusal_category`).
    pub(crate) fn from_backend_category(category: &str) -> Option<Self> {
        match category {
            "unicode-keymap" => Some(Self::Character),
            "fallback-too-slow" => Some(Self::TooSlow),
            "control-characters" => Some(Self::LineBreak),
            "layout-mismatch" | "active-layout-unavailable" | "keyboard-state-busy" => {
                Some(Self::LayoutUnsettled)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Language {
    English,
    German,
    Indonesian,
}

impl Language {
    fn from_env() -> Self {
        let value = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
            .unwrap_or_default();
        Self::from_locale(&value)
    }

    fn from_locale(value: &str) -> Self {
        if value.starts_with("de") {
            Self::German
        } else if value.starts_with("id") {
            Self::Indonesian
        } else {
            Self::English
        }
    }
}

/// Summary, body, and copy-button label. No snippet content.
fn texts(language: Language, reason: Reason) -> (&'static str, String, &'static str) {
    use Language::{English as En, German as De, Indonesian as Id};
    let summary = match (reason, language) {
        (Reason::Interrupted, En) => "WayExpand couldn't finish a snippet",
        (Reason::Interrupted, De) => "WayExpand konnte ein Snippet nicht fertig eingeben",
        (Reason::Interrupted, Id) => "WayExpand tidak dapat menyelesaikan cuplikan",
        (_, En) => "WayExpand didn't type a snippet",
        (_, De) => "WayExpand hat ein Snippet nicht eingegeben",
        (_, Id) => "WayExpand tidak mengetik cuplikan",
    };
    let why = match (reason, language) {
        (Reason::TooLong, En) => "It is longer than this typing route types safely.",
        (Reason::TooLong, De) => "Es ist länger, als dieser Eingabeweg sicher tippen kann.",
        (Reason::TooLong, Id) => {
            "Cuplikan lebih panjang dari yang dapat diketik dengan aman oleh rute ini."
        }
        (Reason::Character, En) => {
            "It contains a character the current keyboard layout cannot type."
        }
        (Reason::Character, De) => {
            "Es enthält ein Zeichen, das die aktuelle Tastaturbelegung nicht tippen kann."
        }
        (Reason::Character, Id) => {
            "Cuplikan berisi karakter yang tidak dapat diketik oleh tata letak papan ketik saat ini."
        }
        (Reason::CursorMove, En) => "It places the cursor, which this typing route cannot do.",
        (Reason::CursorMove, De) => "Es setzt den Cursor, was dieser Eingabeweg nicht kann.",
        (Reason::CursorMove, Id) => {
            "Cuplikan menempatkan kursor, yang tidak dapat dilakukan rute ini."
        }
        (Reason::LayoutUnsettled, En) => {
            "The keyboard layout was changing or could not be confirmed. Try again."
        }
        (Reason::LayoutUnsettled, De) => {
            "Die Tastaturbelegung änderte sich gerade oder ließ sich nicht bestätigen. Versuchen Sie es erneut."
        }
        (Reason::LayoutUnsettled, Id) => {
            "Tata letak papan ketik sedang berubah atau tidak dapat dipastikan. Coba lagi."
        }
        (Reason::TooSlow, En) => "Typing it with this keyboard layout would be too slow.",
        (Reason::TooSlow, De) => "Mit dieser Tastaturbelegung wäre das Tippen zu langsam.",
        (Reason::TooSlow, Id) => "Mengetiknya dengan tata letak papan ketik ini akan terlalu lambat.",
        (Reason::LineBreak, En) => {
            "It contains a line break or tab, which this typing route does not type because Enter could run a command."
        }
        (Reason::LineBreak, De) => {
            "Es enthält einen Zeilenumbruch oder Tabulator, den dieser Eingabeweg nicht tippt, weil Enter einen Befehl ausführen könnte."
        }
        (Reason::LineBreak, Id) => {
            "Cuplikan berisi baris baru atau tab yang tidak diketik rute ini, karena Enter dapat menjalankan perintah."
        }
        (Reason::Interrupted, En) => {
            "Output stopped after it started, and it was not safe to undo or retry."
        }
        (Reason::Interrupted, De) => {
            "Die Ausgabe brach nach dem Start ab; Rückgängigmachen oder Wiederholen war nicht sicher."
        }
        (Reason::Interrupted, Id) => {
            "Keluaran berhenti setelah dimulai, dan tidak aman untuk dibatalkan atau diulang."
        }
    };
    let unchanged = match (reason, language) {
        (Reason::Interrupted, En) => {
            "Your trigger may have been removed and the snippet may be missing or incomplete. Check the text field."
        }
        (Reason::Interrupted, De) => {
            "Ihr Kürzel wurde möglicherweise entfernt und das Snippet fehlt oder ist unvollständig. Prüfen Sie das Textfeld."
        }
        (Reason::Interrupted, Id) => {
            "Pemicu Anda mungkin telah dihapus dan cuplikan mungkin hilang atau tidak lengkap. Periksa kolom teks."
        }
        (_, En) => "Nothing was changed; your trigger is still there.",
        (_, De) => "Es wurde nichts geändert; Ihr Kürzel steht noch da.",
        (_, Id) => "Tidak ada yang diubah; pemicu Anda masih ada.",
    };
    let copy = match language {
        En => "Copy snippet",
        De => "Snippet kopieren",
        Id => "Salin cuplikan",
    };
    (summary, format!("{why} {unchanged}"), copy)
}

/// Label of the action that copies the user's erased trigger back.
fn trigger_label(language: Language) -> &'static str {
    match language {
        Language::English => "Copy trigger",
        Language::German => "Kürzel kopieren",
        Language::Indonesian => "Salin pemicu",
    }
}

struct Notice {
    reason: Reason,
    /// The recovery item the notice's copy buttons read from.
    recovery_id: Option<u64>,
    snippet: bool,
    trigger: bool,
}

use crate::recovery::{ExportableText, Part};

/// One copy of one recovery text: item, part and operation ID.
#[derive(Clone, Copy, Debug)]
struct CopyOperation {
    id: u64,
    part: Part,
    op: u64,
}

struct CopyResultJob {
    /// The notification whose button started the copy; `None` for a
    /// `wayexpand recovery` (CLI or GUI) request, which shows no feedback
    /// notification because its caller reports the outcome itself.
    notice_id: Option<u32>,
    /// The recovery item, text and copy operation this copy exported; its
    /// outcome is recorded only if that operation is still the latest.
    copy: Option<CopyOperation>,
    result: crate::clipboard::CopyResultReceiver,
    deadline: Instant,
}

#[derive(Default)]
struct CopyReporterState {
    generation: u64,
    sender: Option<SyncSender<CopyResultJob>>,
}

static ACTION_LISTENER: OnceLock<bool> = OnceLock::new();
static COPY_REPORTER: OnceLock<Mutex<CopyReporterState>> = OnceLock::new();

fn sender() -> Option<&'static SyncSender<Notice>> {
    static SENDER: OnceLock<Option<SyncSender<Notice>>> = OnceLock::new();
    SENDER
        .get_or_init(|| {
            let (sender, receiver) = mpsc::sync_channel(1);
            std::thread::Builder::new()
                .name("wayexpand-notify".into())
                .spawn(move || notifier(receiver))
                .map_err(|error| warn!(%error, "could not start the notification worker"))
                .ok()
                .map(|_| sender)
        })
        .as_ref()
}

/// Keep a refused snippet for manual recovery and, when `notify` is set,
/// announce it. Never blocks: when a notice is still being sent, this one
/// is dropped, but the snippet stays recoverable through
/// `wayexpand recovery`.
pub(crate) fn announce(
    reason: Reason,
    text: &str,
    class: ClipboardContentClass,
    policy: &OrganizationPolicy,
    notify: bool,
) {
    send(reason, text, None, class, policy, notify);
}

/// Keep output that stopped after it started, so the trigger may be gone:
/// both the snippet and the erased trigger stay recoverable, and the notice
/// (when `notify` is set) offers each. Never blocks.
pub(crate) fn announce_interrupted(
    text: &str,
    trigger: &str,
    class: ClipboardContentClass,
    policy: &OrganizationPolicy,
    notify: bool,
) {
    send(
        Reason::Interrupted,
        text,
        Some(trigger),
        class,
        policy,
        notify,
    );
}

fn send(
    reason: Reason,
    text: &str,
    trigger: Option<&str>,
    class: ClipboardContentClass,
    policy: &OrganizationPolicy,
    notify: bool,
) {
    let allowed = clipboard_action_allowed(
        policy,
        class,
        ClipboardAction::ManualSnippetExport {
            verified_focus: false,
        },
    );
    let exportable = |text: &str| {
        allowed.then(|| ExportableText {
            text: Zeroizing::new(text.to_owned()),
            class,
        })
    };
    let snippet = exportable(text);
    let trigger = trigger
        .filter(|trigger| !trigger.is_empty())
        .and_then(exportable);
    let (has_snippet, has_trigger) = (snippet.is_some(), trigger.is_some());
    // Unit tests must not pop up notifications on the developer's desktop,
    // nor fill the process-wide recovery store that its own tests inspect.
    if cfg!(test) {
        return;
    }
    let recovery_id = crate::recovery::record(reason.as_str(), snippet, trigger, Instant::now());
    if !notify {
        return;
    }
    let Some(sender) = sender() else {
        return;
    };
    let _ = sender.try_send(Notice {
        reason,
        recovery_id,
        snippet: has_snippet,
        trigger: has_trigger,
    });
}

fn session() -> zbus::Result<Connection> {
    Builder::session()?.method_timeout(DBUS_TIMEOUT).build()
}

fn notifier(receiver: Receiver<Notice>) {
    let language = Language::from_env();
    let mut connection: Option<Connection> = None;
    let mut last_id = 0u32;
    let mut last_owner: Option<String> = None;
    start_listener();
    loop {
        let notice = match receiver.recv_timeout(NOTIFIER_IDLE) {
            Ok(notice) => notice,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if connection.is_none() {
            match session() {
                Ok(opened) => {
                    connection = Some(opened);
                }
                Err(error) => {
                    debug!(%error, "no session bus for refusal notifications");
                    continue;
                }
            }
        }
        let Some(bus) = connection.as_ref() else {
            continue;
        };
        // Never offer a copy button that cannot work. Probed here, off the
        // output path.
        let exportable = !matches!(
            crate::clipboard::copy_support(),
            crate::clipboard::CopySupport::Unsupported(_)
        );
        // A notification service that restarted (or was replaced) since the
        // last notice reuses IDs from 1: never ask it to replace an ID that
        // may now belong to another application, and forget the old
        // service's notices so their late actions match nothing.
        let owner = notification_service_owner(bus);
        let target = notice_target(owner.as_deref(), last_owner.as_deref(), last_id);
        if target.forget {
            shown_notices().clear();
        }
        let send = |destination: &str, replaces: u32| {
            show(
                bus,
                destination,
                replaces,
                language,
                notice.reason,
                notice.recovery_id,
                notice.snippet && exportable,
                notice.trigger && exportable,
            )
        };
        // Sent to the unique name just verified, never to the well-known
        // name: a service that restarts in between cannot receive the old
        // instance's replacement ID. If that instance is gone, look up the
        // new owner and submit a fresh notice to it.
        let sent = match send(&target.destination, target.replaces) {
            Err(error) => {
                let now = notification_service_owner(bus);
                match retry_target(owner.as_deref(), now.as_deref()) {
                    Some(destination) => {
                        shown_notices().clear();
                        send(&destination, 0)
                    }
                    None => Err(error),
                }
            }
            sent => sent,
        };
        match sent {
            Ok((id, owner)) => {
                last_id = id;
                shown_notices().record(&owner, id, notice.recovery_id);
                last_owner = Some(owner);
            }
            Err(error) => {
                debug!(%error, "refusal notification was not shown");
                // Reconnect on the next notice; the bus may have restarted,
                // and a restarted notification service reuses IDs, so its
                // old notices' actions must not match anything any more.
                connection = None;
                last_id = 0;
                last_owner = None;
                shown_notices().clear();
            }
        }
    }
}

/// Show (or replace `replaces`) the notice for `reason`; returns its ID and
/// the unique bus name of the service that showed it.
#[allow(clippy::too_many_arguments)]
fn show(
    bus: &Connection,
    destination: &str,
    replaces: u32,
    language: Language,
    reason: Reason,
    recovery_id: Option<u64>,
    copy_allowed: bool,
    trigger_allowed: bool,
) -> zbus::Result<(u32, String)> {
    let (summary, body, copy_label) = texts(language, reason);
    let mut actions: Vec<String> = Vec::new();
    if let Some(recovery_id) = recovery_id {
        if copy_allowed {
            actions.extend([format!("{COPY_ACTION}:{recovery_id}"), copy_label.into()]);
        }
        if trigger_allowed {
            actions.extend([
                format!("{COPY_TRIGGER_ACTION}:{recovery_id}"),
                trigger_label(language).into(),
            ]);
        }
    }
    let mut hints: HashMap<&str, Value> = HashMap::new();
    hints.insert("desktop-entry", Value::from("wayexpand"));
    hints.insert("urgency", Value::U8(1));
    let reply = bus.call_method(
        Some(destination),
        PATH,
        Some(INTERFACE),
        "Notify",
        &(
            "WayExpand",
            replaces,
            "wayexpand",
            summary,
            body.as_str(),
            actions,
            hints,
            -1i32,
        ),
    )?;
    // The unique bus name of the notification service that showed it:
    // notification IDs are only meaningful within that service instance.
    let owner = reply
        .header()
        .sender()
        .map(|name| name.to_string())
        .unwrap_or_default();
    Ok((reply.body().deserialize::<u32>()?, owner))
}

/// Where to send the next notice, and with which replacement ID.
#[derive(Debug, PartialEq, Eq)]
struct NoticeTarget {
    destination: String,
    replaces: u32,
    /// The service instance changed: forget its predecessor's notices.
    forget: bool,
}

/// A notice goes to the unique name that owns the service now. A notice
/// replaces the previous one only when that same instance showed it. With
/// no owner (a service started on demand by D-Bus activation), it goes to
/// the well-known name as a fresh notice, which nothing can misdirect.
fn notice_target(owner: Option<&str>, last_owner: Option<&str>, last_id: u32) -> NoticeTarget {
    match owner {
        Some(owner) if Some(owner) == last_owner => NoticeTarget {
            destination: owner.to_owned(),
            replaces: last_id,
            forget: false,
        },
        Some(owner) => NoticeTarget {
            destination: owner.to_owned(),
            replaces: 0,
            forget: true,
        },
        None => NoticeTarget {
            destination: DESTINATION.to_owned(),
            replaces: 0,
            forget: true,
        },
    }
}

/// After a failed submission to `tried`, where to retry: only when the
/// service changed hands meanwhile, and then as a fresh notice. The same
/// owner failing again is a real failure, not a race.
fn retry_target(tried: Option<&str>, now: Option<&str>) -> Option<String> {
    if tried == now {
        return None;
    }
    Some(now.unwrap_or(DESTINATION).to_owned())
}

/// The unique bus name currently owning the notification service, if any.
fn notification_service_owner(bus: &Connection) -> Option<String> {
    bus.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "GetNameOwner",
        &(DESTINATION,),
    )
    .ok()?
    .body()
    .deserialize::<String>()
    .ok()
}

/// Notifications this daemon showed, newest last, each with the recovery
/// item it offers (if any). A notification ID maps to one item only: a
/// replaced notification that keeps its ID now offers the newer item.
/// Each entry also names the service instance (unique bus name) that
/// showed it, so an action counts only from that same instance.
#[derive(Default)]
struct ShownNotices {
    shown: std::collections::VecDeque<(String, u32, Option<u64>)>,
}

impl ShownNotices {
    fn record(&mut self, owner: &str, notice_id: u32, recovery_id: Option<u64>) {
        // Another service instance: the old one's notices are gone.
        if self.shown.iter().any(|(shown_by, _, _)| shown_by != owner) {
            self.shown.clear();
        }
        self.shown.retain(|(_, id, _)| *id != notice_id);
        self.shown
            .push_back((owner.to_owned(), notice_id, recovery_id));
        while self.shown.len() > SHOWN_NOTICES {
            self.shown.pop_front();
        }
    }

    fn clear(&mut self) {
        self.shown.clear();
    }

    /// The recovery item and text an `ActionInvoked` signal asks for, or
    /// `None` unless the action names an item and that item is exactly the
    /// one this notification is currently showing. Another application's
    /// action, an action of a notification that was since replaced, and a
    /// delayed action from before a notification-service restart all
    /// resolve to nothing.
    fn resolve(&self, sender: &str, notice_id: u32, action: &str) -> Option<(u64, Part)> {
        let (verb, item) = action.split_once(':')?;
        let part = match verb {
            COPY_ACTION => Part::Snippet,
            COPY_TRIGGER_ACTION => Part::Trigger,
            _ => return None,
        };
        let item = item.parse::<u64>().ok()?;
        let shown = self
            .shown
            .iter()
            .rev()
            .find(|(shown_by, id, _)| *id == notice_id && shown_by == sender)?
            .2?;
        (shown == item).then_some((item, part))
    }
}

fn shown_notices() -> std::sync::MutexGuard<'static, ShownNotices> {
    static SHOWN: OnceLock<Mutex<ShownNotices>> = OnceLock::new();
    SHOWN
        .get_or_init(|| Mutex::new(ShownNotices::default()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Start exporting one recovery text, after checking organization policy
/// again (it may have changed since the text was kept).
fn start_copy(
    content: ExportableText,
    ticket: crate::clipboard::CopyTicket,
) -> crate::clipboard::CopyResultReceiver {
    match wayexpand_core::load_organization_policy() {
        Ok(policy)
            if clipboard_action_allowed(
                &policy,
                content.class,
                ClipboardAction::ManualSnippetExport {
                    verified_focus: false,
                },
            ) =>
        {
            crate::clipboard::copy_text(content.text, ticket)
        }
        Ok(_) => immediate_copy_result(crate::clipboard::CopyResult::Rejected(
            "organization policy does not permit clipboard export",
        )),
        Err(error) => {
            debug!(%error, "clipboard copy refused because organization policy is unavailable");
            immediate_copy_result(crate::clipboard::CopyResult::Failed(
                "organization policy could not be checked",
            ))
        }
    }
}

/// The outcome of a `wayexpand recovery copy-*` request.
pub(crate) enum ControlCopy {
    Copied(u64),
    /// Copy operation `op` on item `id` started but did not confirm in
    /// time. The text is kept and the copy-result worker keeps waiting: a
    /// later confirmation retires it, and a failure shows in
    /// `recovery-status`, unless a newer copy of that text started since.
    Pending(u64, u64),
    Failed(u64, &'static str),
    /// This session can never export to the clipboard.
    Unsupported(&'static str),
    Unavailable(crate::recovery::LookupError),
}

/// Copy a recovery text for the control socket and wait briefly for the
/// clipboard to confirm. Success retires the text; anything else keeps it.
/// A copy still unconfirmed after the wait goes to the copy-result worker,
/// as a notification button's copy does, so its outcome is not lost.
pub(crate) fn copy_for_control(id: Option<u64>, part: Part) -> ControlCopy {
    // A temporary failure still tries: the copy reports its own reason and
    // the text is kept for a retry.
    if let crate::clipboard::CopySupport::Unsupported(reason) = crate::clipboard::copy_support() {
        return ControlCopy::Unsupported(reason);
    }
    let (id, content) = match crate::recovery::get(id, part, Instant::now()) {
        Ok(found) => found,
        Err(error) => return ControlCopy::Unavailable(error),
    };
    let Ok(ticket) = crate::clipboard::CopyTicket::new() else {
        return ControlCopy::Failed(id, "could not initialize clipboard cancellation");
    };
    let op = match crate::recovery::begin_copy(id, part, ticket.clone()) {
        crate::recovery::CopyStart::Started(op) => op,
        // One copy at a time: report the pending one instead of starting a
        // second, overlapping export.
        crate::recovery::CopyStart::AlreadyPending(op) => return ControlCopy::Pending(id, op),
        crate::recovery::CopyStart::Gone => {
            return ControlCopy::Unavailable(crate::recovery::LookupError::NotFound)
        }
        crate::recovery::CopyStart::Backpressure => {
            return ControlCopy::Failed(id, COPY_BACKPRESSURE_REASON)
        }
    };
    let copy = CopyOperation { id, part, op };
    let receiver = start_copy(content, ticket);
    match receiver.recv_timeout(CONTROL_COPY_WAIT) {
        Ok(result) => match record_copy_result(copy, result) {
            None => ControlCopy::Copied(id),
            Some(reason) => ControlCopy::Failed(id, reason),
        },
        Err(RecvTimeoutError::Timeout) => {
            if report_copy_result_async(None, receiver, Some(copy)) {
                ControlCopy::Pending(id, op)
            } else {
                let reason = "copy confirmation could not be tracked; inspect the clipboard";
                crate::recovery::finish_copy(id, part, op, Err(reason));
                ControlCopy::Failed(id, reason)
            }
        }
        Err(RecvTimeoutError::Disconnected) => {
            let reason = "clipboard copy stopped without a result";
            crate::recovery::finish_copy(id, part, op, Err(reason));
            ControlCopy::Failed(id, reason)
        }
    }
}

/// Apply one copy outcome to the recovery store: a confirmed copy retires
/// the text, anything else marks it failed and keeps it, in both cases only
/// if the operation is still the latest on that text. Returns the failure
/// reason, or `None` when the copy succeeded.
fn record_copy_result(
    copy: CopyOperation,
    result: crate::clipboard::CopyResult,
) -> Option<&'static str> {
    let outcome = match result {
        crate::clipboard::CopyResult::Copied => Ok(()),
        crate::clipboard::CopyResult::Superseded => Err("replaced by a newer copy request"),
        crate::clipboard::CopyResult::Rejected(reason)
        | crate::clipboard::CopyResult::Failed(reason) => Err(reason),
    };
    crate::recovery::finish_copy(copy.id, copy.part, copy.op, outcome);
    outcome.err()
}

fn start_listener() {
    let started = ACTION_LISTENER.get_or_init(|| {
        std::thread::Builder::new()
            .name("wayexpand-notify-actions".into())
            .spawn(notification_action_listener)
            .map(|_| true)
            .unwrap_or_else(|error| {
                warn!(%error, "could not start the notification action listener");
                false
            })
    });
    if !started {
        debug!("notification actions remain unavailable because their listener did not start");
    }
}

/// One supervised listener reconnects its D-Bus connection instead of
/// leaving a new listener thread behind after each notification-service
/// restart.
fn notification_action_listener() {
    loop {
        let connection = match session() {
            Ok(connection) => connection,
            Err(error) => {
                debug!(%error, "no session bus for notification actions; retrying");
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        let signals = Proxy::new(&connection, DESTINATION, PATH, INTERFACE)
            .and_then(|proxy| proxy.receive_signal("ActionInvoked"));
        let signals = match signals {
            Ok(signals) => signals,
            Err(error) => {
                debug!(%error, "cannot watch notification actions; reconnecting");
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
        };
        for message in signals {
            let Ok((id, action)) = message.body().deserialize::<(u32, String)>() else {
                continue;
            };
            let sender = message
                .header()
                .sender()
                .map(|name| name.to_string())
                .unwrap_or_default();
            let Some((recovery_id, part)) = shown_notices().resolve(&sender, id, &action) else {
                continue;
            };
            let Ok((_, content)) = crate::recovery::get(Some(recovery_id), part, Instant::now())
            else {
                continue;
            };
            let Ok(ticket) = crate::clipboard::CopyTicket::new() else {
                continue;
            };
            let op = match crate::recovery::begin_copy(recovery_id, part, ticket.clone()) {
                crate::recovery::CopyStart::Started(op) => op,
                // One copy at a time: the pending one reports its outcome.
                other => {
                    if let Some(result) = unstarted_notice_copy_feedback(&other) {
                        report_copy_result_async(Some(id), immediate_copy_result(result), None);
                    }
                    continue;
                }
            };
            let copy = CopyOperation {
                id: recovery_id,
                part,
                op,
            };
            if !report_copy_result_async(Some(id), start_copy(content, ticket), Some(copy)) {
                crate::recovery::finish_copy(
                    recovery_id,
                    part,
                    op,
                    Err("copy confirmation could not be tracked"),
                );
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Why a copy was refused while earlier copies are still stopping, for the
/// control path and the notification's copy action alike.
const COPY_BACKPRESSURE_REASON: &str = "earlier copies are still stopping; try again in a moment";

/// Feedback for a notification copy action that did not start: a refusal
/// the user can act on is reported, rather than the click doing nothing.
/// A pending copy reports its own outcome, and a text that is gone has no
/// copy action left to retry.
fn unstarted_notice_copy_feedback(
    start: &crate::recovery::CopyStart,
) -> Option<crate::clipboard::CopyResult> {
    match start {
        crate::recovery::CopyStart::Backpressure => Some(crate::clipboard::CopyResult::Rejected(
            COPY_BACKPRESSURE_REASON,
        )),
        _ => None,
    }
}

fn immediate_copy_result(
    result: crate::clipboard::CopyResult,
) -> crate::clipboard::CopyResultReceiver {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let _ = sender.try_send(result);
    receiver
}

/// Queue a result for the single bounded worker. A full queue drops the
/// feedback job and its receiver; clipboard content is never replayed.
/// Returns whether the worker took the job.
fn report_copy_result_async(
    notice_id: Option<u32>,
    result: crate::clipboard::CopyResultReceiver,
    copy: Option<CopyOperation>,
) -> bool {
    let job = CopyResultJob {
        notice_id,
        copy,
        result,
        deadline: Instant::now() + COPY_RESULT_REPORT_TIMEOUT,
    };
    let Some((generation, sender)) = copy_result_reporter_sender() else {
        warn!(
            ?notice_id,
            "could not start the clipboard copy-result reporter"
        );
        return false;
    };
    let job = match sender.try_send(job) {
        Ok(()) => return true,
        Err(TrySendError::Full(_job)) => {
            debug!(
                ?notice_id,
                "clipboard copy-result queue is full; dropping feedback"
            );
            return false;
        }
        Err(TrySendError::Disconnected(job)) => job,
    };
    retire_copy_result_reporter(generation);
    let Some((_, replacement)) = copy_result_reporter_sender() else {
        warn!(
            ?notice_id,
            "clipboard copy-result reporter stopped and could not restart"
        );
        return false;
    };
    match replacement.try_send(job) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            debug!(
                ?notice_id,
                "clipboard copy-result queue is full; dropping feedback"
            );
            false
        }
        Err(TrySendError::Disconnected(_)) => {
            warn!(
                ?notice_id,
                "restarted clipboard copy-result reporter stopped"
            );
            false
        }
    }
}

fn copy_result_reporter_sender() -> Option<(u64, SyncSender<CopyResultJob>)> {
    let reporter = COPY_REPORTER.get_or_init(|| Mutex::new(CopyReporterState::default()));
    let mut state = reporter
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(sender) = state.sender.as_ref() {
        return Some((state.generation, sender.clone()));
    }

    let (sender, receiver) = copy_result_channel();
    let generation = state.generation.wrapping_add(1).max(1);
    match std::thread::Builder::new()
        .name("wayexpand-copy-results".into())
        .spawn(move || copy_result_reporter(receiver))
    {
        Ok(_) => {
            state.generation = generation;
            state.sender = Some(sender.clone());
            Some((generation, sender))
        }
        Err(error) => {
            warn!(%error, "could not start the clipboard copy-result reporter");
            None
        }
    }
}

fn copy_result_channel() -> (SyncSender<CopyResultJob>, Receiver<CopyResultJob>) {
    mpsc::sync_channel(COPY_RESULT_QUEUE_CAPACITY)
}

fn retire_copy_result_reporter(generation: u64) {
    let Some(reporter) = COPY_REPORTER.get() else {
        return;
    };
    let mut state = reporter
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.generation == generation {
        state.sender = None;
    }
}

/// Wait on the single reporter worker, then show content-free feedback.
fn copy_result_reporter(receiver: Receiver<CopyResultJob>) {
    while let Ok(job) = receiver.recv() {
        let result = job
            .result
            .recv_timeout(job.deadline.saturating_duration_since(Instant::now()))
            .unwrap_or(crate::clipboard::CopyResult::Failed(
                "clipboard copy was not confirmed; inspect the clipboard before retrying",
            ));
        // Only a confirmed copy retires the text; a failed one is marked
        // and can be retried from the notice or with `wayexpand recovery`.
        if let Some(copy) = job.copy {
            record_copy_result(copy, result);
        }
        // A `wayexpand recovery` request reports through its caller and
        // `recovery-status`, not a notification.
        let Some(notice_id) = job.notice_id else {
            continue;
        };
        let (summary, body) = copy_result_notice(result);
        // A delayed result belongs to an earlier refusal action. Show it
        // separately so it cannot replace a newer refusal notification and
        // remove that notification's copy action.
        if let Err(error) = show_copy_result(summary, &body) {
            debug!(%error, notice_id, "could not report clipboard copy result");
        }
    }
}

fn copy_result_notice(result: crate::clipboard::CopyResult) -> (&'static str, String) {
    let (summary, body) = match result {
        crate::clipboard::CopyResult::Copied => (
            "Snippet copied",
            "The snippet is available on your clipboard.".to_owned(),
        ),
        crate::clipboard::CopyResult::Superseded => (
            "Snippet not copied",
            "This copy request was replaced by a newer request.".to_owned(),
        ),
        crate::clipboard::CopyResult::Rejected(reason) => {
            ("Snippet copy rejected", reason.to_owned())
        }
        crate::clipboard::CopyResult::Failed(reason) => (
            "Clipboard copy not confirmed",
            // Failure text is an internal static reason and contains no
            // snippet or clipboard contents.
            reason.to_owned(),
        ),
    };
    (summary, body)
}

fn show_copy_result(summary: &str, body: &str) -> zbus::Result<()> {
    let connection = session()?;
    show_copy_result_on(&connection, summary, body).map(|_| ())
}

fn show_copy_result_on(connection: &Connection, summary: &str, body: &str) -> zbus::Result<u32> {
    let hints: HashMap<&str, Value> = HashMap::new();
    Proxy::new(connection, DESTINATION, PATH, INTERFACE)?.call(
        "Notify",
        &(
            "WayExpand",
            0u32,
            "wayexpand",
            summary,
            body,
            Vec::<&str>::new(),
            hints,
            -1i32,
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_has_text_in_every_language_and_none_contains_content() {
        for language in [Language::English, Language::German, Language::Indonesian] {
            for reason in [
                Reason::TooLong,
                Reason::Character,
                Reason::CursorMove,
                Reason::LayoutUnsettled,
                Reason::TooSlow,
                Reason::LineBreak,
                Reason::Interrupted,
            ] {
                let (summary, body, copy) = texts(language, reason);
                assert!(!summary.is_empty() && !body.is_empty() && !copy.is_empty());
                assert!(!body.contains('{'), "no placeholders: {body}");
            }
        }
    }

    #[test]
    fn clipboard_copy_outcomes_have_distinct_content_free_notices() {
        let copied = copy_result_notice(crate::clipboard::CopyResult::Copied);
        let superseded = copy_result_notice(crate::clipboard::CopyResult::Superseded);
        let rejected = copy_result_notice(crate::clipboard::CopyResult::Rejected("busy"));
        let failed = copy_result_notice(crate::clipboard::CopyResult::Failed("unavailable"));

        assert_eq!(copied.0, "Snippet copied");
        assert_eq!(superseded.0, "Snippet not copied");
        assert_eq!(rejected.0, "Snippet copy rejected");
        assert_eq!(failed.0, "Clipboard copy not confirmed");
        for (_, body) in [copied, superseded, rejected, failed] {
            assert!(!body.contains("private snippet text"));
        }
    }

    #[test]
    fn a_refused_notification_copy_is_reported_not_ignored() {
        let feedback = unstarted_notice_copy_feedback(&crate::recovery::CopyStart::Backpressure)
            .expect("backpressure must be reported");
        let (summary, body) = copy_result_notice(feedback);
        assert_eq!(summary, "Snippet copy rejected");
        assert!(body.contains("try again in a moment"), "{body}");
        assert!(unstarted_notice_copy_feedback(&crate::recovery::CopyStart::Gone).is_none());
        assert!(
            unstarted_notice_copy_feedback(&crate::recovery::CopyStart::AlreadyPending(1))
                .is_none()
        );
    }

    #[test]
    fn copy_result_reporting_queue_is_bounded() {
        let (sender, receiver) = copy_result_channel();
        for notice_id in 0..COPY_RESULT_QUEUE_CAPACITY as u32 {
            assert!(sender
                .try_send(CopyResultJob {
                    notice_id: Some(notice_id),
                    copy: None,
                    result: immediate_copy_result(crate::clipboard::CopyResult::Copied),
                    deadline: Instant::now() + COPY_RESULT_REPORT_TIMEOUT,
                })
                .is_ok());
        }
        assert!(matches!(
            sender.try_send(CopyResultJob {
                notice_id: Some(COPY_RESULT_QUEUE_CAPACITY as u32),
                copy: None,
                result: immediate_copy_result(crate::clipboard::CopyResult::Copied),
                deadline: Instant::now() + COPY_RESULT_REPORT_TIMEOUT,
            }),
            Err(TrySendError::Full(_))
        ));
        drop(receiver);
    }

    // A copy that confirms after `wayexpand recovery` stopped waiting goes
    // to the copy-result worker, which retires the text on success and
    // marks it failed otherwise. No notification is shown for these.
    #[test]
    fn a_copy_finishing_after_the_control_wait_still_updates_the_store() {
        let _guard = crate::recovery::global_store_test_lock();
        crate::recovery::clear_for_test();
        let text = |value: &str| {
            Some(ExportableText {
                text: Zeroizing::new(value.into()),
                class: ClipboardContentClass::public_text(),
            })
        };
        let wait_for = |done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            done()
        };

        let copied =
            crate::recovery::record("character", text("one"), None, Instant::now()).unwrap();
        let failed =
            crate::recovery::record("character", text("two"), None, Instant::now()).unwrap();
        for (id, outcome) in [
            (copied, crate::clipboard::CopyResult::Copied),
            (
                failed,
                crate::clipboard::CopyResult::Failed("clipboard unavailable"),
            ),
        ] {
            // As for a real session, the ticket is done once the result
            // is in: a failure is then final.
            let crate::recovery::CopyStart::Started(op) = crate::recovery::begin_copy(
                id,
                Part::Snippet,
                crate::clipboard::CopyTicket::finished_for_test(),
            ) else {
                panic!("a copy should start");
            };
            let (late, receiver) = mpsc::sync_channel(1);
            assert!(report_copy_result_async(
                None,
                receiver,
                Some(CopyOperation {
                    id,
                    part: Part::Snippet,
                    op
                })
            ));
            // The result arrives after the caller was told "pending".
            late.send(outcome).unwrap();
        }

        assert!(wait_for(&|| crate::recovery::get(
            Some(copied),
            Part::Snippet,
            Instant::now()
        )
        .is_err()));
        assert!(wait_for(&|| {
            let status = crate::recovery::status_json(Instant::now());
            status["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == failed && item["snippet_copy"] == "failed")
        }));
        let status = crate::recovery::status_json(Instant::now());
        assert_eq!(status["items"][0]["copy_failure"], "clipboard unavailable");
        assert!(crate::recovery::get(Some(failed), Part::Snippet, Instant::now()).is_ok());
        crate::recovery::clear_for_test();
    }

    #[test]
    fn notices_go_to_the_verified_owner_and_replace_only_its_own() {
        // Same instance as last time: replace its notice, at its unique name.
        assert_eq!(
            notice_target(Some(":1.40"), Some(":1.40"), 42),
            NoticeTarget {
                destination: ":1.40".to_owned(),
                replaces: 42,
                forget: false
            }
        );
        // Restarted (WE-1210-32, WE-1211-04): fresh notice to the new
        // instance's unique name; the old ID is never sent anywhere.
        assert_eq!(
            notice_target(Some(":1.77"), Some(":1.40"), 42),
            NoticeTarget {
                destination: ":1.77".to_owned(),
                replaces: 0,
                forget: true
            }
        );
        // Not running (activatable): fresh notice via the well-known name.
        assert_eq!(
            notice_target(None, Some(":1.40"), 42),
            NoticeTarget {
                destination: DESTINATION.to_owned(),
                replaces: 0,
                forget: true
            }
        );
        // The verified owner went away before the Notify reached it: retry
        // once, fresh, at the new owner (or the well-known name to activate
        // one). The same owner failing is not retried.
        assert_eq!(
            retry_target(Some(":1.40"), Some(":1.77")),
            Some(":1.77".to_owned())
        );
        assert_eq!(
            retry_target(Some(":1.40"), None),
            Some(DESTINATION.to_owned())
        );
        assert_eq!(retry_target(Some(":1.40"), Some(":1.40")), None);
        assert_eq!(retry_target(None, None), None);
    }

    // WE-1210-23: a notification action copies only the item that exact
    // notification shows now.
    #[test]
    fn notification_actions_resolve_only_to_the_item_shown() {
        const SERVER: &str = ":1.40";
        let mut shown = ShownNotices::default();
        shown.record(SERVER, 42, Some(1));
        assert_eq!(
            shown.resolve(SERVER, 42, "copy:1"),
            Some((1, Part::Snippet))
        );
        assert_eq!(
            shown.resolve(SERVER, 42, "copy-trigger:1"),
            Some((1, Part::Trigger))
        );

        // The server kept ID 42 when the notice was replaced for item 2:
        // its buttons now copy item 2, and a delayed click on the old
        // button (still naming item 1) copies nothing.
        shown.record(SERVER, 42, Some(2));
        assert_eq!(
            shown.resolve(SERVER, 42, "copy:2"),
            Some((2, Part::Snippet))
        );
        assert_eq!(shown.resolve(SERVER, 42, "copy:1"), None);

        // A notice without recovery text offers no action.
        shown.record(SERVER, 43, None);
        assert_eq!(shown.resolve(SERVER, 43, "copy:2"), None);

        // Not ours, malformed, or the old unnumbered form.
        for (notice, action) in [(7, "copy:2"), (42, "copy"), (42, "copy:x"), (42, "open:2")] {
            assert_eq!(
                shown.resolve(SERVER, notice, action),
                None,
                "{notice} {action}"
            );
        }

        // An action signal from any other bus name (another service, or a
        // client imitating one) is ignored, even with a matching ID.
        assert_eq!(shown.resolve(":1.99", 42, "copy:2"), None);

        // The service restarted under a new unique name without any failed
        // submission in between (WE-1210-32): showing the next notice
        // forgets the old instance's notices, and a delayed action from the
        // old instance copies nothing even though the new one reuses ID 42.
        const RESTARTED: &str = ":1.77";
        shown.record(RESTARTED, 42, Some(3));
        assert_eq!(shown.resolve(SERVER, 42, "copy:2"), None);
        assert_eq!(shown.resolve(SERVER, 42, "copy:3"), None);
        assert_eq!(
            shown.resolve(RESTARTED, 42, "copy:3"),
            Some((3, Part::Snippet))
        );

        // Cleared after a failed submission, too.
        shown.clear();
        assert_eq!(shown.resolve(RESTARTED, 42, "copy:3"), None);

        // Bounded.
        shown.record(RESTARTED, 42, Some(3));
        for id in 100..100 + SHOWN_NOTICES as u32 {
            shown.record(RESTARTED, id, Some(9));
        }
        assert_eq!(
            shown.resolve(RESTARTED, 42, "copy:3"),
            None,
            "the oldest is forgotten"
        );
    }

    #[test]
    fn locale_selects_language() {
        assert_eq!(Language::from_locale("de_DE.UTF-8"), Language::German);
        assert_eq!(Language::from_locale("id_ID.UTF-8"), Language::Indonesian);
        assert_eq!(Language::from_locale("en_GB.UTF-8"), Language::English);
        assert_eq!(Language::from_locale(""), Language::English);
    }

    #[test]
    fn backend_categories_map_to_reasons() {
        assert_eq!(
            Reason::from_backend_category("unicode-keymap"),
            Some(Reason::Character)
        );
        assert_eq!(
            Reason::from_backend_category("layout-mismatch"),
            Some(Reason::LayoutUnsettled)
        );
        assert_eq!(Reason::from_backend_category("something-else"), None);
    }

    /// Shows one notice on the real session bus, replaces it, and closes it.
    /// Run by hand: `cargo test -p wayexpand-daemon live_refusal_notice -- --ignored`.
    #[test]
    #[ignore = "shows a notification on the desktop"]
    fn live_refusal_notice_is_shown_replaced_and_closed() {
        let bus = session().expect("session bus");
        let first = show(
            &bus,
            DESTINATION,
            0,
            Language::English,
            Reason::TooLong,
            Some(1),
            true,
            false,
        )
        .expect("Notify");
        assert_ne!(first.0, 0);
        assert!(
            !first.1.is_empty(),
            "the showing service's bus name is known"
        );
        let first = first.0;
        let replaced = show(
            &bus,
            DESTINATION,
            first,
            Language::German,
            Reason::Character,
            Some(2),
            true,
            false,
        )
        .expect("Notify")
        .0;
        assert_eq!(
            replaced, first,
            "a newer refusal replaces the visible notice"
        );
        let copy_result =
            show_copy_result_on(&bus, "Copy result", "The test notification was accepted.")
                .expect("copy-result Notify decodes the returned u32 notification ID");
        std::thread::sleep(Duration::from_secs(2));
        Proxy::new(&bus, DESTINATION, PATH, INTERFACE)
            .unwrap()
            .call::<_, _, ()>("CloseNotification", &(first,))
            .expect("CloseNotification");
        Proxy::new(&bus, DESTINATION, PATH, INTERFACE)
            .unwrap()
            .call::<_, _, ()>("CloseNotification", &(copy_result,))
            .expect("CloseNotification");
    }
}
