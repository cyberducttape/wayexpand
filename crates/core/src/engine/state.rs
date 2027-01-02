//! Input and expansion state contracts owned by the engine.

use crate::{ClipboardContentClass, CommandConfig, KeyChord};
use std::{fmt, ops::Deref, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;
use zeroize::{Zeroize, Zeroizing};

/// Owned transient text that is overwritten when its last owner is dropped.
/// Clones receive their own protected allocation, and Debug never exposes
/// plaintext payloads.
#[derive(Clone, Default)]
pub struct SensitiveText {
    text: Zeroizing<String>,
    clipboard_class: ClipboardContentClass,
    /// The snippet's formatted (HTML) version, when it has one. It belongs
    /// to the snippet's own text: characters later pushed onto `text` are
    /// not in it.
    html: Option<std::sync::Arc<Zeroizing<String>>>,
}

// Equality is about the payload. Privacy classification is separate metadata
// queried explicitly by clipboard policy and must not make equivalent text
// compare unequal in backend actions or expansion-result parity checks.
impl PartialEq for SensitiveText {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SensitiveText {}

impl SensitiveText {
    pub fn new(value: impl Into<String>) -> Self {
        Self {
            text: Zeroizing::new(value.into()),
            clipboard_class: ClipboardContentClass::default(),
            html: None,
        }
    }

    pub fn as_str(&self) -> &str {
        self.text.as_str()
    }

    pub(crate) fn byte_capacity(&self) -> usize {
        self.text.capacity()
    }

    /// Move the protected allocation into an ordinary string for a public API
    /// that explicitly returns rendered text to its caller.
    pub fn into_string(mut self) -> String {
        std::mem::take(&mut *self.text)
    }

    pub fn into_zeroizing(self) -> Zeroizing<String> {
        self.text
    }

    /// Origin metadata used by manual clipboard export policy. Default
    /// constructed sensitive text is unclassified and cannot be exported.
    pub fn clipboard_content_class(&self) -> ClipboardContentClass {
        self.clipboard_class
    }

    pub(crate) fn set_clipboard_content_class(&mut self, class: ClipboardContentClass) {
        self.clipboard_class = class;
    }

    /// The formatted (HTML) version of the snippet's own text, if any.
    pub fn html(&self) -> Option<&str> {
        self.html.as_deref().map(|html| html.as_str())
    }

    pub(crate) fn set_html(&mut self, html: Option<std::sync::Arc<Zeroizing<String>>>) {
        self.html = html;
    }

    pub fn push(&mut self, character: char) {
        self.reserve_zeroizing(character.len_utf8());
        self.text.push(character);
    }

    pub fn push_str(&mut self, value: &str) {
        self.reserve_zeroizing(value.len());
        self.text.push_str(value);
    }

    /// Grow without letting the allocator free an unwiped copy. A plain
    /// `String::push_str` reallocation releases the old buffer as-is, which
    /// would leave plaintext behind in freed heap memory.
    fn reserve_zeroizing(&mut self, additional: usize) {
        let needed = self.text.len().saturating_add(additional);
        if needed <= self.text.capacity() {
            return;
        }
        let mut grown = String::with_capacity(needed.max(self.text.capacity().saturating_mul(2)));
        grown.push_str(&self.text);
        // Dropping the Zeroizing wrapper wipes the old allocation, including
        // its spare capacity, before it is released.
        drop(Zeroizing::new(std::mem::replace(&mut *self.text, grown)));
    }

    pub fn pop(&mut self) -> Option<char> {
        self.text.pop()
    }

    pub fn zeroize(&mut self) {
        self.text.zeroize();
        self.html = None;
    }
}

impl fmt::Debug for SensitiveText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}

impl Deref for SensitiveText {
    type Target = String;

    fn deref(&self) -> &Self::Target {
        &self.text
    }
}

impl AsRef<str> for SensitiveText {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<String> for SensitiveText {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for SensitiveText {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl PartialEq<str> for SensitiveText {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for SensitiveText {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for SensitiveText {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other
    }
}

#[cfg(test)]
mod sensitive_text_tests {
    use super::SensitiveText;
    use zeroize::Zeroize;

    #[test]
    fn clones_are_independently_zeroizing_and_debug_is_redacted() {
        let value = SensitiveText::from("transient replacement secret");
        let clone = value.clone();
        assert_eq!(value.as_str(), clone.as_str());
        assert_ne!(value.as_ptr(), clone.as_ptr());
        assert_eq!(format!("{value:?}"), "[REDACTED]");
        assert!(!format!("{value:?}").contains("transient replacement secret"));
    }

    #[test]
    fn growth_preserves_content_and_keeps_capacity_ahead_of_length() {
        let mut value = SensitiveText::new(String::with_capacity(2));
        value.push_str("ab");
        value.push('c');
        value.push_str("defghijklmnop");
        assert_eq!(value.as_str(), "abcdefghijklmnop");
        assert!(value.capacity() >= value.len());
    }

    #[test]
    fn explicit_zeroize_overwrites_retained_bytes() {
        let mut value = SensitiveText::from("transaction plaintext");
        let pointer = value.as_ptr();
        let length = value.len();
        value.text.zeroize();

        assert!(value.is_empty());
        let residual = unsafe { std::slice::from_raw_parts(pointer, length) };
        assert!(residual.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn input_events_redact_text_from_debug_and_zeroize_discarded_payloads() {
        let mut event = super::InputEvent::Text("sensitive typed text".to_owned());
        let pointer = match &event {
            super::InputEvent::Text(text) => text.as_ptr(),
            _ => unreachable!(),
        };
        let length = match &event {
            super::InputEvent::Text(text) => text.len(),
            _ => unreachable!(),
        };
        assert!(!format!("{event:?}").contains("sensitive typed text"));

        event.zeroize_sensitive_data();

        let residual = unsafe { std::slice::from_raw_parts(pointer, length) };
        assert!(residual.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn input_event_debug_redacts_window_metadata() {
        let event = super::InputEvent::WindowChanged(Some(super::WindowContext {
            app_id: Some("private.application".into()),
            title: Some("password: hunter2".into()),
            instance_id: Some("secret-instance".into()),
        }));
        let debug = format!("{event:?}");
        assert!(debug.contains("redacted"));
        assert!(!debug.contains("private.application"));
        assert!(!debug.contains("hunter2"));
        assert!(!debug.contains("secret-instance"));
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// One committed Unicode scalar. Physical key routes use this to avoid
    /// allocating an owned string for ordinary printable keys.
    TextChar(char),
    Text(String),
    Key(KeyChord),
    Backspace,
    EndOfInput,
    Delimiter(char),
    Reset,
    FocusChanged {
        sensitive: bool,
    },
    CompositionChanged {
        active: bool,
    },
    PauseChanged(bool),
    WindowChanged(Option<WindowContext>),
}

impl InputEvent {
    /// Overwrite user text and focused-window metadata before dropping an
    /// event that was discarded at a subsystem boundary.
    pub fn zeroize_sensitive_data(&mut self) {
        match self {
            Self::Text(text) => text.zeroize(),
            Self::TextChar(character) | Self::Delimiter(character) => character.zeroize(),
            Self::WindowChanged(Some(window)) => {
                if let Some(app_id) = &mut window.app_id {
                    app_id.zeroize();
                }
                if let Some(title) = &mut window.title {
                    title.zeroize();
                }
                if let Some(instance_id) = &mut window.instance_id {
                    instance_id.zeroize();
                }
            }
            _ => {}
        }
    }
}

impl fmt::Debug for InputEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(_) => formatter.debug_tuple("Text").field(&"[redacted]").finish(),
            Self::TextChar(_) => formatter
                .debug_tuple("TextChar")
                .field(&"[redacted]")
                .finish(),
            Self::Delimiter(_) => formatter
                .debug_tuple("Delimiter")
                .field(&"[redacted]")
                .finish(),
            Self::WindowChanged(Some(_)) => formatter
                .debug_tuple("WindowChanged")
                .field(&"[redacted]")
                .finish(),
            Self::Key(chord) => formatter.debug_tuple("Key").field(chord).finish(),
            Self::WindowChanged(None) => formatter.write_str("WindowChanged(None)"),
            Self::Backspace => formatter.write_str("Backspace"),
            Self::EndOfInput => formatter.write_str("EndOfInput"),
            Self::Reset => formatter.write_str("Reset"),
            Self::FocusChanged { sensitive } => formatter
                .debug_struct("FocusChanged")
                .field("sensitive", sensitive)
                .finish(),
            Self::CompositionChanged { active } => formatter
                .debug_struct("CompositionChanged")
                .field("active", active)
                .finish(),
            Self::PauseChanged(paused) => {
                formatter.debug_tuple("PauseChanged").field(paused).finish()
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowContext {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub instance_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct NormalizedWindowContext {
    pub(super) app_id: Option<String>,
    pub(super) title: Option<String>,
    pub(super) instance_id: Option<String>,
}

/// Identifies one deferred match, so that its outcome can only ever settle
/// that match. Never reused within a process, also not by another engine: a
/// result from before a reload means nothing to the new engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReservationId(u64);

impl ReservationId {
    pub(super) fn next() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// The deferred matches whose outcome is known, so that a second report about
/// one changes nothing. Later input can release a match's reservation before
/// its first outcome arrives, so a missing reservation alone does not say that.
///
/// Bounded: once an ID is dropped, it and every older one count as settled.
/// Ignoring a very late report costs a statistic; acting on a repeated one
/// could erase the user's text.
#[derive(Debug, Clone, Default)]
pub(super) struct SettledMatches {
    recent: std::collections::VecDeque<ReservationId>,
    all_up_to: Option<ReservationId>,
}

impl SettledMatches {
    const REMEMBERED: usize = 256;

    /// Record an outcome for `id`; false if it already had one.
    pub(super) fn settle(&mut self, id: ReservationId) -> bool {
        if self.all_up_to.is_some_and(|last| id <= last) || self.recent.contains(&id) {
            return false;
        }
        if self.recent.len() == Self::REMEMBERED {
            self.all_up_to = self.all_up_to.max(self.recent.pop_front());
        }
        self.recent.push_back(id);
        true
    }
}

/// How many steps left the cursor goes from the end of `insert` and the
/// reinserted delimiter to where `cursor_offset` (grapheme clusters from the
/// end of `insert`) points. The delimiter is not simply one more step: it can
/// join the cluster before it.
pub(super) fn cursor_steps(
    insert: &str,
    reinsert_after: Option<char>,
    cursor_offset: Option<usize>,
) -> Option<usize> {
    let position = cluster_position(insert, cursor_offset?);
    Some(match reinsert_after {
        None => clusters_from(insert, position),
        Some(character) => {
            let mut text = SensitiveText::from(insert.to_owned());
            text.push(character);
            clusters_from(&text, position)
        }
    })
}

/// Byte position `offset` grapheme clusters before the end of `text`.
fn cluster_position(text: &str, offset: usize) -> usize {
    let after: usize = text.graphemes(true).rev().take(offset).map(str::len).sum();
    text.len() - after
}

/// How many grapheme clusters of `text` begin at or after byte `position`:
/// the cursor steps from the end of the text back to there.
fn clusters_from(text: &str, position: usize) -> usize {
    text.grapheme_indices(true)
        .rev()
        .take_while(|(start, _)| *start >= position)
        .count()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpansionResult {
    pub snippet_id: Arc<str>,
    pub trigger: Arc<str>,
    pub matched_text: SensitiveText,
    pub insert: SensitiveText,
    pub cursor_offset: Option<usize>,
    pub reinsert_after: Option<char>,
    pub command_backed: bool,
    pub undoable: bool,
    /// Characters a host appended to `matched_text` and `insert` after the
    /// engine produced this result (see [`ExpansionResult::fold_typed_suffix`]).
    pub folded_suffix_chars: usize,
    /// The deferred match this settles; `None` for immediate matches,
    /// inserts and undo.
    pub reservation: Option<ReservationId>,
}

impl ExpansionResult {
    /// The snippet's own text: `insert` without characters folded in from
    /// what the user typed after the trigger.
    pub fn replacement_text(&self) -> &str {
        let insert = self.insert.as_str();
        if self.folded_suffix_chars == 0 {
            return insert;
        }
        let end = insert
            .char_indices()
            .rev()
            .nth(self.folded_suffix_chars - 1)
            .map_or(0, |(index, _)| index);
        &insert[..end]
    }

    /// Put the finished output in, keeping the placeholder's clipboard class.
    pub(super) fn set_output(&mut self, mut output: SensitiveText) {
        output.set_clipboard_content_class(self.insert.clipboard_content_class());
        self.insert = output;
    }

    /// Whether applying this leaves the caret before the end of what it typed.
    pub(super) fn moves_caret(&self) -> bool {
        self.cursor_steps().is_some_and(|steps| steps > 0)
    }

    /// Byte position in `insert` that `cursor_offset` names.
    fn cursor_position(&self) -> Option<usize> {
        self.cursor_offset
            .map(|offset| cluster_position(&self.insert, offset))
    }

    /// How many steps left the cursor goes once `insert` and the reinserted
    /// delimiter are typed, in grapheme clusters.
    pub fn cursor_steps(&self) -> Option<usize> {
        cursor_steps(&self.insert, self.reinsert_after, self.cursor_offset)
    }

    /// Fold a character the user already typed into the target after the
    /// trigger into this transaction: it is erased with the trigger and typed
    /// again after the replacement. A requested cursor position stays at the
    /// same place inside the replacement.
    pub fn fold_typed_suffix(&mut self, character: char) {
        let position = self.cursor_position();
        self.matched_text.push(character);
        self.insert.push(character);
        self.folded_suffix_chars += 1;
        // Not simply one more: a combining mark joins the cluster before it.
        self.cursor_offset = position.map(|position| clusters_from(&self.insert, position));
    }
}

#[derive(Debug, Clone)]
pub struct PendingExpansionResult {
    pub(super) reservation: ReservationId,
    pub(super) snippet_id: Arc<str>,
    pub trigger: Arc<str>,
    pub matched_text: SensitiveText,
    pub template_text: SensitiveText,
    pub cursor_offset: Option<usize>,
    pub reinsert_after: Option<char>,
    pub(super) max_replacement_size: usize,
    pub(super) config_index: usize,
    pub(super) generation: u64,
    /// Focus context at the moment the trigger was consumed. Deferred
    /// command results must not be rendered after this context changes.
    pub(super) captured_window: Option<crate::WindowContext>,
    pub(super) propagate_case: bool,
    pub(super) cache_ms: u64,
    pub(super) cached_output: Option<SensitiveText>,
    pub(super) undoable: bool,
    pub command: Option<Arc<CommandConfig>>,
    pub(super) form_template: Option<Arc<str>>,
    pub(super) form: Option<Arc<Vec<crate::FormField>>>,
}

impl PendingExpansionResult {
    /// The match this result settles; see
    /// [`ExpansionEngine::restore_deferred_match`](super::ExpansionEngine::restore_deferred_match).
    pub fn reservation(&self) -> ReservationId {
        self.reservation
    }

    /// Whether more text followed this match within the same event. A host
    /// whose application already has the whole event must not replace it:
    /// the match is no longer what precedes the caret.
    pub fn is_superseded(&self) -> bool {
        !self.undoable
    }

    /// Whether this result opens a snippet form, whose values arrive after
    /// the key that completed the trigger.
    pub fn opens_form(&self) -> bool {
        self.form.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingExpansionDispatch {
    Ready(ExpansionResult),
    Queued,
}

#[derive(Debug, Clone)]
pub struct MatchPlan {
    pub snippet_id: Arc<str>,
    pub matched_text: SensitiveText,
    pub terminating_char: Option<char>,
    pub cursor_offset: Option<usize>,
    pub generation: u64,
    pub trigger_config: Arc<str>,
    pub replacement_text: SensitiveText,
    pub command: Option<Arc<CommandConfig>>,
    pub propagate_case: bool,
    pub form_template: Option<Arc<str>>,
    pub form: Option<Arc<Vec<crate::FormField>>>,
}

impl MatchPlan {
    pub fn is_command_backed(&self) -> bool {
        self.command.is_some()
    }
}
