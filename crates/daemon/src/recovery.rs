//! Manual recovery of refused or interrupted output.
//!
//! When the route refuses a snippet, or output stops after the trigger may
//! have been erased, the snippet (and, for an interruption, the trigger the
//! user typed) is kept here so the user can copy it and paste it themselves.
//! The desktop notification's copy buttons and `wayexpand recovery` both
//! read from this store, so recovery does not depend on the notification:
//! it still works when notifications are disabled, dismissed, replaced by a
//! newer one, or never shown.
//!
//! A copy never removes the text by itself. Only a clipboard copy that
//! reports success retires that part, so a failed or unconfirmed export can
//! be retried. Items are kept in memory only (never written to disk, lost
//! when the daemon restarts), at most [`MAX_ITEMS`] at a time, and are wiped
//! after [`RECOVERY_WINDOW`] or when discarded.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use wayexpand_core::ClipboardContentClass;
use zeroize::Zeroizing;

pub(crate) const RECOVERY_WINDOW: Duration = Duration::from_secs(600);
pub(crate) const MAX_ITEMS: usize = 3;

/// Which text of an item to copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Snippet,
    Trigger,
}

impl Part {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Snippet => "snippet",
            Self::Trigger => "trigger",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "snippet" => Some(Self::Snippet),
            "trigger" => Some(Self::Trigger),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ExportableText {
    pub(crate) text: Zeroizing<String>,
    pub(crate) class: ClipboardContentClass,
}

// Never print the text: debug output can reach logs.
impl std::fmt::Debug for ExportableText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExportableText")
            .field("chars", &self.text.chars().count())
            .field("class", &self.class)
            .finish()
    }
}

struct Item {
    id: u64,
    reason: &'static str,
    snippet: Option<ExportableText>,
    trigger: Option<ExportableText>,
    created: Instant,
    until: Instant,
    notice_id: Option<u32>,
}

impl Item {
    fn part(&self, part: Part) -> Option<&ExportableText> {
        match part {
            Part::Snippet => self.snippet.as_ref(),
            Part::Trigger => self.trigger.as_ref(),
        }
    }

    fn is_empty(&self) -> bool {
        self.snippet.is_none() && self.trigger.is_none()
    }
}

#[derive(Default)]
struct Store {
    next_id: u64,
    items: VecDeque<Item>,
}

impl Store {
    fn expire(&mut self, now: Instant) {
        self.items
            .retain(|item| now < item.until && !item.is_empty());
    }
}

static STORE: Mutex<Store> = Mutex::new(Store {
    next_id: 0,
    items: VecDeque::new(),
});

fn store() -> std::sync::MutexGuard<'static, Store> {
    STORE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Why an item cannot be copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LookupError {
    /// No item with that ID (or none at all) is held.
    NotFound,
    /// The item holds no such text: a trigger is kept only for interrupted
    /// output, and a part that was copied successfully is retired.
    PartUnavailable,
}

impl LookupError {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not-found",
            Self::PartUnavailable => "part-unavailable",
        }
    }
}

/// Keep texts for manual recovery and return the item's ID, or `None` when
/// there is nothing to keep (policy forbids export).
pub(crate) fn record(
    reason: &'static str,
    snippet: Option<ExportableText>,
    trigger: Option<ExportableText>,
    now: Instant,
) -> Option<u64> {
    if snippet.is_none() && trigger.is_none() {
        return None;
    }
    let mut store = store();
    store.expire(now);
    store.next_id = store.next_id.wrapping_add(1).max(1);
    let id = store.next_id;
    while store.items.len() >= MAX_ITEMS {
        store.items.pop_front();
    }
    store.items.push_back(Item {
        id,
        reason,
        snippet,
        trigger,
        created: now,
        until: now + RECOVERY_WINDOW,
        notice_id: None,
    });
    Some(id)
}

/// Remember which desktop notification offers item `id`.
pub(crate) fn link_notice(id: u64, notice_id: u32) {
    if let Some(item) = store().items.iter_mut().find(|item| item.id == id) {
        item.notice_id = Some(notice_id);
    }
}

/// A copy of the text for `part` of item `id`, or of the newest item that
/// has it when `id` is `None`. The item keeps its text.
pub(crate) fn get(
    id: Option<u64>,
    part: Part,
    now: Instant,
) -> Result<(u64, ExportableText), LookupError> {
    let mut store = store();
    store.expire(now);
    let item = match id {
        Some(id) => store
            .items
            .iter()
            .find(|item| item.id == id)
            .ok_or(LookupError::NotFound)?,
        None => {
            if store.items.is_empty() {
                return Err(LookupError::NotFound);
            }
            store
                .items
                .iter()
                .rev()
                .find(|item| item.part(part).is_some())
                .ok_or(LookupError::PartUnavailable)?
        }
    };
    let text = item.part(part).ok_or(LookupError::PartUnavailable)?;
    Ok((item.id, text.clone()))
}

/// The item offered by notification `notice_id`, for its copy button.
pub(crate) fn get_for_notice(
    notice_id: u32,
    part: Part,
    now: Instant,
) -> Option<(u64, ExportableText)> {
    let id = {
        let mut store = store();
        store.expire(now);
        store
            .items
            .iter()
            .find(|item| item.notice_id == Some(notice_id))?
            .id
    };
    get(Some(id), part, now).ok()
}

/// A clipboard copy of `part` succeeded: wipe that text. The item goes
/// once both texts are gone.
pub(crate) fn retire(id: u64, part: Part) {
    let mut store = store();
    if let Some(item) = store.items.iter_mut().find(|item| item.id == id) {
        match part {
            Part::Snippet => item.snippet = None,
            Part::Trigger => item.trigger = None,
        }
    }
    store.items.retain(|item| !item.is_empty());
}

/// Wipe item `id`, or every item when `id` is `None`. Returns how many
/// items were removed.
pub(crate) fn discard(id: Option<u64>) -> usize {
    let mut store = store();
    let before = store.items.len();
    match id {
        Some(id) => store.items.retain(|item| item.id != id),
        None => store.items.clear(),
    }
    before - store.items.len()
}

/// What is held, without any text: IDs, reasons, which parts, and ages.
pub(crate) fn status_json(now: Instant) -> serde_json::Value {
    let mut store = store();
    store.expire(now);
    let items = store
        .items
        .iter()
        .rev()
        .map(|item| {
            serde_json::json!({
                "id": item.id,
                "reason": item.reason,
                "snippet": item.snippet.is_some(),
                "trigger": item.trigger.is_some(),
                "age_seconds": now.saturating_duration_since(item.created).as_secs(),
                "expires_in_seconds": item.until.saturating_duration_since(now).as_secs(),
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "items": items,
        "window_seconds": RECOVERY_WINDOW.as_secs(),
        "max_items": MAX_ITEMS,
        "persisted": false,
    })
}

#[cfg(test)]
pub(crate) fn clear_for_test() {
    *store() = Store::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Option<ExportableText> {
        Some(ExportableText {
            text: Zeroizing::new(value.into()),
            class: ClipboardContentClass::public_text(),
        })
    }

    // The store is process-global; one test exercises it end to end so
    // parallel tests cannot interleave.
    #[test]
    fn recovery_survives_until_a_successful_copy_or_expiry() {
        clear_for_test();
        let now = Instant::now();
        assert_eq!(record("character", None, None, now), None);
        let refused = record("character", text("snippet one"), None, now).unwrap();
        let interrupted = record("interrupted", text("snippet two"), text(";trig"), now).unwrap();

        // Reading does not consume: a failed export can be retried.
        for _ in 0..2 {
            let (id, copy) = get(None, Part::Snippet, now).unwrap();
            assert_eq!((id, copy.text.as_str()), (interrupted, "snippet two"));
        }
        let (id, copy) = get(None, Part::Trigger, now).unwrap();
        assert_eq!((id, copy.text.as_str()), (interrupted, ";trig"));
        assert_eq!(
            get(Some(refused), Part::Trigger, now).unwrap_err(),
            LookupError::PartUnavailable
        );

        // A notice links to its item; a replaced notice does not lose it.
        link_notice(refused, 41);
        link_notice(interrupted, 42);
        assert_eq!(get_for_notice(41, Part::Snippet, now).unwrap().0, refused);
        assert!(get_for_notice(7, Part::Snippet, now).is_none());

        // Only a successful copy retires a part; the item goes when empty.
        retire(interrupted, Part::Snippet);
        assert_eq!(
            get(Some(interrupted), Part::Snippet, now).unwrap_err(),
            LookupError::PartUnavailable
        );
        retire(interrupted, Part::Trigger);
        assert_eq!(
            get(Some(interrupted), Part::Snippet, now).unwrap_err(),
            LookupError::NotFound
        );

        // Status never carries text.
        let status = status_json(now).to_string();
        assert!(status.contains("\"reason\":\"character\""));
        assert!(!status.contains("snippet one"));

        // Bounded, oldest first out.
        for index in 0..MAX_ITEMS {
            record("too-long", text(&format!("filler {index}")), None, now);
        }
        assert_eq!(
            get(Some(refused), Part::Snippet, now).unwrap_err(),
            LookupError::NotFound
        );

        // Expiry and discard wipe.
        assert_eq!(
            get(None, Part::Snippet, now + RECOVERY_WINDOW).unwrap_err(),
            LookupError::NotFound
        );
        let kept = record("too-long", text("kept"), None, now).unwrap();
        record("too-long", text("other"), None, now).unwrap();
        assert_eq!(discard(Some(kept)), 1);
        assert_eq!(discard(None), 1);
        assert_eq!(
            get(None, Part::Snippet, now).unwrap_err(),
            LookupError::NotFound
        );
        clear_for_test();
    }
}
