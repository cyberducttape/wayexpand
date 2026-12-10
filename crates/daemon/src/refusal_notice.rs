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
const COPY_ACTION: &str = "copy";
const COPY_TRIGGER_ACTION: &str = "copy-trigger";
/// How long the refused text stays available to the copy action. It is
/// zeroized afterwards, or as soon as a newer refusal replaces it.
const COPY_WINDOW: Duration = Duration::from_secs(120);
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
    content: Option<ExportableText>,
    /// The trigger the user typed, offered only when output may have erased
    /// it, so the user can restore their own input.
    trigger: Option<ExportableText>,
}

struct ExportableText {
    text: Zeroizing<String>,
    class: ClipboardContentClass,
}

/// The texts the copy actions may still put on the clipboard. Each is taken
/// once; the slot is dropped when both are gone or the window expires.
struct Copyable {
    id: u32,
    content: Option<ExportableText>,
    trigger: Option<ExportableText>,
    until: Instant,
}

struct CopyResultJob {
    notice_id: u32,
    result: crate::clipboard::CopyResultReceiver,
    deadline: Instant,
}

#[derive(Default)]
struct CopyReporterState {
    generation: u64,
    sender: Option<SyncSender<CopyResultJob>>,
}

static COPYABLE: Mutex<Option<Copyable>> = Mutex::new(None);
static ACTION_LISTENER: OnceLock<bool> = OnceLock::new();
static COPY_REPORTER: OnceLock<Mutex<CopyReporterState>> = OnceLock::new();

fn copyable() -> std::sync::MutexGuard<'static, Option<Copyable>> {
    COPYABLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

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

/// Announce a refused snippet. Never blocks: when a notice is still being
/// sent, this one is dropped.
pub(crate) fn announce(
    reason: Reason,
    text: &str,
    class: ClipboardContentClass,
    policy: &OrganizationPolicy,
) {
    // Unit tests must not pop up notifications on the developer's desktop.
    if cfg!(test) {
        return;
    }
    send(reason, text, None, class, policy);
}

/// Announce output that stopped after it started, so the trigger may be
/// gone. Offers the snippet and the erased trigger, each copied only when
/// its action is pressed. Never blocks.
pub(crate) fn announce_interrupted(
    text: &str,
    trigger: &str,
    class: ClipboardContentClass,
    policy: &OrganizationPolicy,
) {
    if cfg!(test) {
        return;
    }
    send(Reason::Interrupted, text, Some(trigger), class, policy);
}

fn send(
    reason: Reason,
    text: &str,
    trigger: Option<&str>,
    class: ClipboardContentClass,
    policy: &OrganizationPolicy,
) {
    let Some(sender) = sender() else {
        return;
    };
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
    let _ = sender.try_send(Notice {
        reason,
        content: exportable(text),
        trigger: trigger
            .filter(|trigger| !trigger.is_empty())
            .and_then(exportable),
    });
}

fn session() -> zbus::Result<Connection> {
    Builder::session()?.method_timeout(DBUS_TIMEOUT).build()
}

fn notifier(receiver: Receiver<Notice>) {
    let language = Language::from_env();
    let mut connection: Option<Connection> = None;
    let mut last_id = 0u32;
    start_listener();
    loop {
        let notice = match receiver.recv_timeout(COPY_WINDOW) {
            Ok(notice) => notice,
            Err(RecvTimeoutError::Timeout) => {
                expire_copyable(Instant::now());
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        expire_copyable(Instant::now());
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
        let sent = show(
            bus,
            last_id,
            language,
            notice.reason,
            notice.content.is_some(),
            notice.trigger.is_some(),
        );
        match sent {
            Ok(id) => {
                last_id = id;
                *copyable() =
                    (notice.content.is_some() || notice.trigger.is_some()).then(|| Copyable {
                        id,
                        content: notice.content,
                        trigger: notice.trigger,
                        until: Instant::now() + COPY_WINDOW,
                    });
            }
            Err(error) => {
                debug!(%error, "refusal notification was not shown");
                // Reconnect on the next notice; the bus may have restarted.
                connection = None;
            }
        }
    }
}

/// Show (or replace `replaces`) the notice for `reason`; returns its ID.
fn show(
    bus: &Connection,
    replaces: u32,
    language: Language,
    reason: Reason,
    copy_allowed: bool,
    trigger_allowed: bool,
) -> zbus::Result<u32> {
    let (summary, body, copy_label) = texts(language, reason);
    let mut actions = Vec::new();
    if copy_allowed {
        actions.extend([COPY_ACTION, copy_label]);
    }
    if trigger_allowed {
        actions.extend([COPY_TRIGGER_ACTION, trigger_label(language)]);
    }
    let mut hints: HashMap<&str, Value> = HashMap::new();
    hints.insert("desktop-entry", Value::from("wayexpand"));
    hints.insert("urgency", Value::U8(1));
    Proxy::new(bus, DESTINATION, PATH, INTERFACE)?.call(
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
    )
}

fn expire_copyable(now: Instant) {
    let mut slot = copyable();
    if slot.as_ref().is_some_and(|entry| now >= entry.until) {
        *slot = None;
    }
}

/// Take the text for a pressed copy action on notification `id`, if it is
/// the current notice and has not expired.
fn take_for_action(id: u32, action: &str, now: Instant) -> Option<ExportableText> {
    let mut slot = copyable();
    let entry = slot
        .as_mut()
        .filter(|entry| entry.id == id && now < entry.until)?;
    let taken = match action {
        COPY_ACTION => entry.content.take(),
        COPY_TRIGGER_ACTION => entry.trigger.take(),
        _ => None,
    };
    if entry.content.is_none() && entry.trigger.is_none() {
        *slot = None;
    }
    taken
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
            if let Some(content) = take_for_action(id, &action, Instant::now()) {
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
                        let result = crate::clipboard::copy_text(content.text);
                        report_copy_result_async(id, result);
                    }
                    Ok(_) => report_copy_result_async(
                        id,
                        immediate_copy_result(crate::clipboard::CopyResult::Rejected(
                            "organization policy does not permit clipboard export",
                        )),
                    ),
                    Err(error) => {
                        debug!(%error, "clipboard copy action refused because organization policy is unavailable");
                        report_copy_result_async(
                            id,
                            immediate_copy_result(crate::clipboard::CopyResult::Failed(
                                "organization policy could not be checked",
                            )),
                        );
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(250));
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
fn report_copy_result_async(notice_id: u32, result: crate::clipboard::CopyResultReceiver) {
    let job = CopyResultJob {
        notice_id,
        result,
        deadline: Instant::now() + COPY_RESULT_REPORT_TIMEOUT,
    };
    let Some((generation, sender)) = copy_result_reporter_sender() else {
        warn!(
            notice_id,
            "could not start the clipboard copy-result reporter"
        );
        return;
    };
    match sender.try_send(job) {
        Ok(()) => {}
        Err(TrySendError::Full(_job)) => {
            debug!(
                notice_id,
                "clipboard copy-result queue is full; dropping feedback"
            );
        }
        Err(TrySendError::Disconnected(job)) => {
            retire_copy_result_reporter(generation);
            let Some((_, replacement)) = copy_result_reporter_sender() else {
                warn!(
                    notice_id,
                    "clipboard copy-result reporter stopped and could not restart"
                );
                return;
            };
            if let Err(error) = replacement.try_send(job) {
                match error {
                    TrySendError::Full(_) => {
                        debug!(
                            notice_id,
                            "clipboard copy-result queue is full; dropping feedback"
                        );
                    }
                    TrySendError::Disconnected(_) => {
                        warn!(
                            notice_id,
                            "restarted clipboard copy-result reporter stopped"
                        );
                    }
                }
            }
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
        let (summary, body) = copy_result_notice(result);
        // A delayed result belongs to an earlier refusal action. Show it
        // separately so it cannot replace a newer refusal notification and
        // remove that notification's copy action.
        if let Err(error) = show_copy_result(summary, &body) {
            debug!(%error, notice_id = job.notice_id, "could not report clipboard copy result");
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
    fn copy_result_reporting_queue_is_bounded() {
        let (sender, receiver) = copy_result_channel();
        for notice_id in 0..COPY_RESULT_QUEUE_CAPACITY as u32 {
            assert!(sender
                .try_send(CopyResultJob {
                    notice_id,
                    result: immediate_copy_result(crate::clipboard::CopyResult::Copied),
                    deadline: Instant::now() + COPY_RESULT_REPORT_TIMEOUT,
                })
                .is_ok());
        }
        assert!(matches!(
            sender.try_send(CopyResultJob {
                notice_id: COPY_RESULT_QUEUE_CAPACITY as u32,
                result: immediate_copy_result(crate::clipboard::CopyResult::Copied),
                deadline: Instant::now() + COPY_RESULT_REPORT_TIMEOUT,
            }),
            Err(TrySendError::Full(_))
        ));
        drop(receiver);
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
        let first =
            show(&bus, 0, Language::English, Reason::TooLong, false, false).expect("Notify");
        assert_ne!(first, 0);
        let replaced = show(
            &bus,
            first,
            Language::German,
            Reason::Character,
            false,
            false,
        )
        .expect("Notify");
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

    #[test]
    fn copy_action_takes_only_the_current_unexpired_text_once() {
        let now = Instant::now();
        let text = |value: &str| ExportableText {
            text: Zeroizing::new(value.into()),
            class: ClipboardContentClass::public_text(),
        };
        *copyable() = Some(Copyable {
            id: 7,
            content: Some(text("snippet")),
            trigger: None,
            until: now + COPY_WINDOW,
        });
        assert!(
            take_for_action(6, COPY_ACTION, now).is_none(),
            "an older notification"
        );
        let content = take_for_action(7, COPY_ACTION, now).expect("current action");
        assert_eq!(content.text.as_str(), "snippet");
        assert_eq!(content.class, ClipboardContentClass::public_text());
        assert!(
            take_for_action(7, COPY_ACTION, now).is_none(),
            "action is consumed once"
        );
        assert!(copyable().is_none(), "nothing left to copy");

        // An interrupted transaction offers both; taking one keeps the other.
        *copyable() = Some(Copyable {
            id: 9,
            content: Some(text("snippet")),
            trigger: Some(text(";sig")),
            until: now + COPY_WINDOW,
        });
        assert!(take_for_action(9, "unknown", now).is_none());
        let trigger = take_for_action(9, COPY_TRIGGER_ACTION, now).expect("trigger action");
        assert_eq!(trigger.text.as_str(), ";sig");
        assert!(take_for_action(9, COPY_TRIGGER_ACTION, now).is_none());
        assert_eq!(
            take_for_action(9, COPY_ACTION, now)
                .expect("snippet still offered")
                .text
                .as_str(),
            "snippet"
        );
        assert!(copyable().is_none());

        *copyable() = Some(Copyable {
            id: 8,
            content: Some(text("snippet")),
            trigger: None,
            until: now,
        });
        assert!(take_for_action(8, COPY_ACTION, now).is_none(), "expired");
        expire_copyable(now);
        assert!(copyable().is_none(), "expired text is dropped");
    }
}
