//! Pure text and replacement helpers for the protocol-neutral IBus adapter.

use wayexpand_core::limits::MAX_TRIGGER_CHARS;
use wayexpand_core::{ExpansionResult, SensitiveText};
use zeroize::Zeroize;

use super::IbusAction;

/// The client's text around the cursor as last reported through
/// `SetSurroundingText`, advanced locally by the edits this engine emits.
/// Positions are in Unicode scalar values, as IBus reports them.
///
/// The text is the user's document: it is never printed, every character an
/// edit discards is wiped, the window is allocated once so appends never
/// leave an unwiped copy behind, and the rest is wiped on drop.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct SurroundingText {
    text: Vec<char>,
    cursor: usize,
    anchor: usize,
    /// Characters kept before the cursor (see [`surrounding_window_chars`]).
    window: usize,
}

impl std::fmt::Debug for SurroundingText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SurroundingText")
            .field("chars", &self.text.len())
            .field("cursor", &self.cursor)
            .field("anchor", &self.anchor)
            .finish()
    }
}

impl Drop for SurroundingText {
    fn drop(&mut self) {
        self.text.zeroize();
    }
}

/// A buffer that holds the whole window without reallocating. `apply`
/// drops text beyond the window before it appends, so the buffer never
/// holds more than `window` characters.
fn window_buffer(window: usize) -> Vec<char> {
    Vec::with_capacity(window)
}

/// How much text before the cursor to keep. The longest delivered text is a
/// match plus one boundary character, and a match (a regex one included)
/// is never longer than the matching buffer, so this tail is enough for
/// every replacement precondition and local edit. It is at least one
/// longest literal trigger plus a boundary, and at most `max_buffer_chars`
/// (4,096) plus one, which bounds memory per IBus context.
pub(super) fn surrounding_window_chars(max_buffer_chars: usize) -> usize {
    max_buffer_chars.max(MAX_TRIGGER_CHARS) + 1
}

impl SurroundingText {
    /// Whether the client reported a noncollapsed selection.
    pub(super) fn is_selection(&self) -> bool {
        self.anchor != self.cursor
    }

    pub(super) fn new(text: &str, cursor: usize, anchor: usize, window: usize) -> Option<Self> {
        if anchor != cursor {
            // A selection is never a valid replacement target. Do not retain
            // document text just to remember that it must be refused.
            return Some(Self {
                text: Vec::new(),
                cursor: 0,
                anchor: 1,
                window,
            });
        }
        // IBus positions count Unicode scalar values, while Rust strings use
        // UTF-8 byte offsets. Small contexts use one simple pass; large ones
        // locate the cursor byte and collect only the bounded Unicode tail.
        let mut preceding = window_buffer(window);
        if cursor <= window {
            preceding.extend(text.chars().take(cursor));
            if preceding.len() != cursor {
                preceding.zeroize();
                return None;
            }
        } else {
            let mut scalar_cursor = 0;
            let mut byte_cursor = text.len();
            for (byte, _) in text.char_indices() {
                if scalar_cursor == cursor {
                    byte_cursor = byte;
                    break;
                }
                scalar_cursor += 1;
            }
            if scalar_cursor != cursor {
                return None;
            }
            preceding.extend(text[..byte_cursor].chars().rev().take(window));
            preceding.reverse();
        }
        let cursor = preceding.len();
        Some(Self {
            text: preceding,
            cursor,
            anchor: cursor,
            window,
        })
    }

    /// Adopt a new window size after a configuration reload, without
    /// waiting for the client to report its text again. A smaller window
    /// wipes and drops the oldest text at once. A larger one keeps all the
    /// text already known, moved to a buffer that holds the new window (the
    /// old buffer is wiped), and never invents text the client did not
    /// report. A selection stays a selection.
    pub(super) fn resize_window(&mut self, window: usize) {
        self.window = window;
        if self.cursor != self.anchor || self.cursor > self.text.len() {
            return;
        }
        let discard = self.cursor.saturating_sub(window);
        if discard > 0 {
            self.text[..discard].zeroize();
            self.text.drain(..discard);
            self.cursor -= discard;
            self.anchor = self.cursor;
        }
        if self.text.capacity() < window {
            let mut grown = window_buffer(window);
            grown.extend(self.text.iter().copied());
            self.text.zeroize();
            self.text = grown;
        }
    }

    /// Whether `expected` is exactly the text before a collapsed cursor.
    pub(super) fn ends_with_at_cursor(&self, expected: &str) -> bool {
        if self.cursor != self.anchor || self.cursor > self.text.len() {
            return false;
        }
        let expected: Vec<char> = expected.chars().collect();
        self.text[..self.cursor].ends_with(&expected)
    }

    /// Apply an emitted action. Returns false when the model can no longer
    /// describe the client, so the caller drops it.
    pub(super) fn apply(&mut self, action: &IbusAction) -> bool {
        if self.cursor != self.anchor || self.cursor > self.text.len() {
            return false;
        }
        match action {
            IbusAction::DeleteSurroundingText { nchars } => {
                let count = *nchars as usize;
                let Some(start) = self.cursor.checked_sub(count) else {
                    return false;
                };
                self.text[start..self.cursor].zeroize();
                self.text.drain(start..self.cursor);
                self.cursor = start;
            }
            // Preedit is not part of the document.
            IbusAction::UpdatePreedit(_) => {}
            IbusAction::CommitText(text) => {
                let mut inserted: Vec<char> = text.chars().rev().take(self.window).collect();
                inserted.reverse();
                let keep = self.window.saturating_sub(inserted.len());
                let discard = self.cursor.saturating_sub(keep);
                self.text[self.cursor..].zeroize();
                self.text.truncate(self.cursor);
                self.text[..discard].zeroize();
                self.text.drain(..discard);
                self.text.extend(inserted.iter().copied());
                inserted.zeroize();
                self.cursor = self.text.len();
            }
        }
        self.anchor = self.cursor;
        true
    }
}

/// Plan a replacement: the text already in the client document that must be
/// deleted, and the delete/commit actions that replace it.
///
/// `key_delivered` says whether the key that completed the match has reached
/// the client. A synchronous match consumes that key, so an immediate
/// trigger's final character was never delivered and a boundary match's
/// delimiter is carried by the replacement instead. An asynchronous match
/// committed the key when the command was queued, so the whole trigger and
/// any delimiter are in the document.
pub(super) fn replacement_actions(
    result: &ExpansionResult,
    key_delivered: bool,
) -> (SensitiveText, Vec<IbusAction>) {
    let mut delivered = result.matched_text.clone();
    match (key_delivered, result.reinsert_after) {
        (true, Some(delimiter)) => delivered.push(delimiter),
        (false, None) => {
            delivered.pop();
        }
        _ => {}
    }
    let mut actions = Vec::with_capacity(2);
    let delete_chars = delivered.chars().count();
    if delete_chars > 0 {
        actions.push(IbusAction::DeleteSurroundingText {
            nchars: delete_chars as u32,
        });
    }
    let mut replacement = result.insert.clone();
    if let Some(character) = result.reinsert_after {
        replacement.push(character);
    }
    actions.push(IbusAction::CommitText(replacement));
    (delivered, actions)
}

/// Convert the XKB keysym that IBus supplies to the character it types.
/// Layout, dead-key and Compose resolution has already happened before IBus
/// receives the event. Conversion follows xkbcommon's
/// `xkb_keysym_to_utf32` (via `xkeysym`), so legacy keysyms and keypad digits
/// resolve like explicit Unicode keysyms. Control characters other than tab
/// and newline are not text.
pub(super) fn keysym_to_char(keysym: u32) -> Option<char> {
    match keysym {
        xkeysym::key::Tab | xkeysym::key::KP_Tab => Some('\t'),
        xkeysym::key::Return | xkeysym::key::KP_Enter => Some('\n'),
        _ => xkeysym::Keysym::new(keysym)
            .key_char()
            .filter(|character| !character.is_control()),
    }
}

#[cfg(test)]
mod surrounding_text_tests {
    use super::{surrounding_window_chars, SurroundingText};
    use wayexpand_core::limits::MAX_TRIGGER_CHARS;

    const SURROUNDING_WINDOW_CHARS: usize = MAX_TRIGGER_CHARS + 1;
    use crate::IbusAction;
    use wayexpand_core::SensitiveText;

    #[test]
    fn the_window_covers_the_matching_buffer_and_a_boundary() {
        assert_eq!(surrounding_window_chars(8), MAX_TRIGGER_CHARS + 1);
        assert_eq!(surrounding_window_chars(128), 129);
        assert_eq!(surrounding_window_chars(512), 513);
        assert_eq!(surrounding_window_chars(4096), 4097);
        let document = "b".repeat(600);
        let surrounding = SurroundingText::new(&document, 600, 600, 513).unwrap();
        assert!(surrounding.ends_with_at_cursor(&"b".repeat(513)));
        assert!(!surrounding.ends_with_at_cursor(&"b".repeat(514)));
    }

    #[test]
    fn resizing_the_window_keeps_known_text_and_never_invents_any() {
        let document = format!("{}漢🙂é", "b".repeat(597));
        let cursor = document.chars().count();
        // Grow: only the 129 characters already known remain known.
        let mut surrounding = SurroundingText::new(&document, cursor, cursor, 129).unwrap();
        surrounding.resize_window(513);
        assert!(surrounding.text.capacity() >= 513);
        assert!(surrounding.ends_with_at_cursor(&format!("{}漢🙂é", "b".repeat(126))));
        assert!(!surrounding.ends_with_at_cursor(&format!("{}漢🙂é", "b".repeat(127))));
        // Text typed afterwards accumulates up to the new window.
        for _ in 0..400 {
            assert!(surrounding.apply(&IbusAction::CommitText(SensitiveText::from("c"))));
        }
        assert_eq!(surrounding.text.len(), 513);
        // Shrink: retention respects the smaller window immediately, and
        // offsets stay in Unicode scalars.
        let mut surrounding = SurroundingText::new(&document, cursor, cursor, 513).unwrap();
        surrounding.resize_window(129);
        assert_eq!(surrounding.text.len(), 129);
        assert!(surrounding.ends_with_at_cursor("b漢🙂é"));
        assert!(surrounding.apply(&IbusAction::DeleteSurroundingText { nchars: 2 }));
        assert!(surrounding.ends_with_at_cursor("b漢"));
        // A selection stays refused.
        let mut selected = SurroundingText::new("sample", 4, 2, 129).unwrap();
        selected.resize_window(513);
        assert!(!selected.ends_with_at_cursor(""));
    }

    #[test]
    fn cursor_offsets_remain_unicode_scalar_based() {
        let text = SurroundingText::new("🌍a漢b", 3, 3, SURROUNDING_WINDOW_CHARS).unwrap();
        assert!(text.ends_with_at_cursor("a漢"));
        assert!(!text.ends_with_at_cursor("漢b"));
    }

    #[test]
    fn selection_and_out_of_range_cursor_fail_closed() {
        let selected = SurroundingText::new("sample", 4, 2, SURROUNDING_WINDOW_CHARS).unwrap();
        assert!(!selected.ends_with_at_cursor("samp"));
        assert!(SurroundingText::new("sample", 7, 7, SURROUNDING_WINDOW_CHARS).is_none());
    }

    #[test]
    fn large_documents_retain_only_a_unicode_safe_trigger_window() {
        let document = "漢🙂é".repeat(20_000);
        let cursor = document.chars().count();
        let mut surrounding =
            SurroundingText::new(&document, cursor, cursor, SURROUNDING_WINDOW_CHARS).unwrap();
        assert_eq!(surrounding.text.len(), SURROUNDING_WINDOW_CHARS);
        assert!(surrounding.ends_with_at_cursor("漢🙂é"));
        assert!(!surrounding.ends_with_at_cursor(&"x".repeat(SURROUNDING_WINDOW_CHARS + 1)));

        assert!(surrounding.apply(&IbusAction::DeleteSurroundingText { nchars: 3 }));
        assert!(surrounding.apply(&IbusAction::CommitText(SensitiveText::from("🐈"))));
        assert!(surrounding.ends_with_at_cursor("🐈"));
        assert!(surrounding.text.len() <= SURROUNDING_WINDOW_CHARS);
    }
}
