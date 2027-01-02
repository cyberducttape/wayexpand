//! Input event processing and expansion computation.
//!
//! Processes input events (text, keys, delimiters, window changes) through the
//! expansion engine, managing buffer state, window context, and pause/focus state.

use super::matching;
use super::{ExpansionEngine, ExpansionResult, InputEvent, PendingExpansionResult};
use super::{MAX_RESULTS_PER_EVENT, MAX_RESULT_BYTES_PER_EVENT};
use crate::MatchMode;
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use zeroize::{Zeroize, Zeroizing};

const GRAPHEME_CHUNK_CHARS: usize = 64;

struct MatchSuffix {
    index: usize,
    raw_length: usize,
    uses_normalized_scratch: bool,
    normalized_length: usize,
}

/// Reusable storage for matching buffers that are not already NFC. The raw
/// view is needed for grapheme segmentation; the normalized scalar positions
/// map the selected trigger back to the exact source range to erase.
#[derive(Default)]
pub(super) struct MatchScratch {
    raw: String,
    normalized: Vec<char>,
    source_starts: Vec<usize>,
}

impl MatchScratch {
    pub(super) fn zeroize_contents(&mut self) {
        // Wipe used bytes/scalars before resetting lengths, while retaining
        // warmed allocations for the next input event.
        self.raw.as_mut_str().zeroize();
        self.normalized.as_mut_slice().zeroize();
        self.source_starts.as_mut_slice().zeroize();
    }

    pub(super) fn clear(&mut self) {
        self.zeroize_contents();
        self.raw.clear();
        self.normalized.clear();
        self.source_starts.clear();
    }

    #[cfg(test)]
    pub(super) fn capacities(&self) -> (usize, usize, usize) {
        (
            self.raw.capacity(),
            self.normalized.capacity(),
            self.source_starts.capacity(),
        )
    }

    #[cfg(test)]
    pub(super) fn contents_are_zeroized(&self) -> bool {
        self.raw.bytes().all(|byte| byte == 0)
            && self.normalized.iter().all(|character| *character == '\0')
            && self.source_starts.iter().all(|offset| *offset == 0)
    }
}

impl Drop for MatchScratch {
    fn drop(&mut self) {
        self.clear();
    }
}

impl ExpansionEngine {
    /// Length, in characters, of the longest end of the typed buffer that is
    /// the start of (or all of) a configured trigger: the text a host that
    /// cannot delete must still hold back. Zero when nothing typed could
    /// become a trigger. Matching may still apply rules this ignores (case
    /// normalization, word boundaries), so a host must check that a match's
    /// typed part lies within what it held before replacing it.
    pub fn held_trigger_prefix_chars(&self) -> usize {
        let longest = self.matcher.max_trigger_chars().min(self.buffer.len());
        (1..=longest)
            .rev()
            .find(|&length| {
                self.matcher.is_trigger_prefix_where(
                    self.buffer.iter().skip(self.buffer.len() - length).copied(),
                    self.eligible_triggers.as_ref(),
                )
            })
            .unwrap_or(0)
    }

    /// Apply the state transition for an ordinary key event without taking
    /// ownership of the chord. Key events never produce text matches; the
    /// daemon can perform hotkey lookup separately using the same borrowed
    /// chord.
    pub fn process_key_state(&mut self, chord: &crate::KeyChord) {
        // This is the ImmediateProcessor key-event path. Keep its ordering in
        // sync with process_event_into: processor hook, undo invalidation,
        // then generation/state update.
        ImmediateProcessor::before_event(self);
        self.invalidate_undo_unless_chord(chord);
        self.note_key_event();
    }

    /// Process an input event through the expansion state machine.
    ///
    /// The public entry point lives in this module so event processing remains
    /// separated from matching policy, transaction handling, and command
    /// runtime ownership as those implementations continue to be extracted.
    pub fn process(&mut self, event: InputEvent) -> Vec<ExpansionResult> {
        let mut results = Vec::new();
        self.process_into(event, &mut results);
        results
    }

    /// Process an event into caller-owned storage, clearing previous results
    /// while retaining the vector's allocation for reuse.
    pub fn process_into(&mut self, event: InputEvent, results: &mut Vec<ExpansionResult>) {
        self.process_internal_into(event, results);
        debug_assert!(self.buffer.len() <= self.max_buffer_chars);
    }

    /// Process borrowed text as one text event into reusable result storage.
    /// Matching still advances once per Unicode scalar value.
    pub fn process_text_into(&mut self, text: &str, results: &mut Vec<ExpansionResult>) {
        self.process_text_event_into::<ImmediateProcessor>(text, results);
        debug_assert!(self.buffer.len() <= self.max_buffer_chars);
    }

    /// Process one already-decoded character without constructing a temporary
    /// `String`, retaining the caller's immediate-result buffer.
    pub fn process_text_char_into(&mut self, character: char, results: &mut Vec<ExpansionResult>) {
        let mut encoded = [0; 4];
        self.process_text_into(character.encode_utf8(&mut encoded), results);
    }

    /// Process input while reserving command-backed matches for caller policy
    /// approval and later dispatch.
    pub fn process_deferred(&mut self, event: InputEvent) -> Vec<PendingExpansionResult> {
        let mut results = Vec::new();
        self.process_deferred_into(event, &mut results);
        results
    }

    /// Process an event into reusable pending-result storage. Results own
    /// their dispatch data and can safely outlive this call or a later reload.
    pub fn process_deferred_into(
        &mut self,
        event: InputEvent,
        results: &mut Vec<PendingExpansionResult>,
    ) {
        self.process_deferred_internal_into(event, results);
        debug_assert!(self.buffer.len() <= self.max_buffer_chars);
    }

    /// Process one decoded character through deferred matching without an
    /// intermediate event `String`. Deferred results remain fully owned.
    pub fn process_deferred_char_into(
        &mut self,
        character: char,
        results: &mut Vec<PendingExpansionResult>,
    ) {
        let mut encoded = [0; 4];
        self.process_text_event_into::<DeferredProcessor>(
            character.encode_utf8(&mut encoded),
            results,
        );
        debug_assert!(self.buffer.len() <= self.max_buffer_chars);
    }

    /// Convenience wrapper for callers that process a single decoded
    /// character and do not retain result storage between events.
    pub fn process_deferred_char(&mut self, character: char) -> Vec<PendingExpansionResult> {
        let mut results = Vec::new();
        self.process_deferred_char_into(character, &mut results);
        results
    }

    /// Clear matcher history when the preceding document text is already
    /// present but was not observed as user input. Word-boundary matches then
    /// remain conservative until a real boundary is typed.
    pub fn reset_with_unknown_preceding_text(&mut self) {
        self.on_reset();
        self.buffer_truncated = true;
    }
}

/// The policy-specific part of taking a match. The event transitions and
/// character scanner below are shared; only match execution and undo metadata
/// differ between synchronous and deferred callers.
trait MatchProcessor {
    type Output;

    fn before_event(engine: &mut ExpansionEngine);
    fn before_character(engine: &mut ExpansionEngine);
    fn take(
        engine: &mut ExpansionEngine,
        config_index: usize,
        length: usize,
        terminator: Option<char>,
    ) -> Option<Self::Output>;
    fn output_bytes(output: &Self::Output) -> usize;
    /// Whether the output is final and leaves the caret inside what it
    /// typed. Deferred output is judged when its host commits it.
    fn moves_caret(output: &Self::Output) -> bool;
    fn invalidate_outputs(engine: &mut ExpansionEngine, outputs: &mut [Self::Output]);
    fn finish_end_of_input(engine: &ExpansionEngine, output: Self::Output) -> Self::Output;
}

struct ImmediateProcessor;
struct DeferredProcessor;

impl MatchProcessor for ImmediateProcessor {
    type Output = ExpansionResult;

    fn before_event(_: &mut ExpansionEngine) {}

    fn before_character(_: &mut ExpansionEngine) {}

    fn take(
        engine: &mut ExpansionEngine,
        config_index: usize,
        length: usize,
        terminator: Option<char>,
    ) -> Option<Self::Output> {
        engine.take_match(config_index, length, terminator)
    }

    fn output_bytes(output: &Self::Output) -> usize {
        output.trigger.len().saturating_add(output.insert.len())
    }

    fn moves_caret(output: &Self::Output) -> bool {
        output.moves_caret()
    }

    fn invalidate_outputs(engine: &mut ExpansionEngine, _: &mut [Self::Output]) {
        engine.clear_undo_state();
    }

    fn finish_end_of_input(_: &ExpansionEngine, output: Self::Output) -> Self::Output {
        output
    }
}

impl MatchProcessor for DeferredProcessor {
    type Output = PendingExpansionResult;

    fn before_event(engine: &mut ExpansionEngine) {
        engine.restore_deferred_matches();
    }

    fn before_character(engine: &mut ExpansionEngine) {
        engine.restore_stale_command_reservations();
    }

    fn take(
        engine: &mut ExpansionEngine,
        config_index: usize,
        length: usize,
        terminator: Option<char>,
    ) -> Option<Self::Output> {
        engine.take_match_deferred(config_index, length, terminator)
    }

    fn output_bytes(output: &Self::Output) -> usize {
        output
            .trigger
            .len()
            .saturating_add(output.template_text.len())
    }

    fn moves_caret(_: &Self::Output) -> bool {
        false
    }

    fn invalidate_outputs(_: &mut ExpansionEngine, outputs: &mut [Self::Output]) {
        for output in outputs {
            output.undoable = false;
        }
    }

    fn finish_end_of_input(engine: &ExpansionEngine, mut output: Self::Output) -> Self::Output {
        output.generation = engine.input_generation;
        output
    }
}

/// What the buffer's current suffix means once a character has been appended.
enum SettledMatch {
    /// Keep buffering: nothing matched, a longer trigger could still follow,
    /// or a word-boundary trigger is still waiting for its boundary.
    Continue,
    /// The matcher pointed at an expansion that the current configuration no
    /// longer has. Drop the buffered text instead of matching it.
    Stale,
    /// Take this match, then clear the buffer.
    Take { config_index: usize, length: usize },
}

/// Event handling shared by the immediate and deferred processors.
///
/// These two processors differ only in how a match is taken and reported;
/// every event that merely advances engine state behaves identically in both.
/// Keeping those bodies in one place is not tidiness -- a fix applied to one
/// copy and missed in the other is a silent behavioural split between the
/// immediate path and the deferred path the daemon actually runs.
impl ExpansionEngine {
    fn bump_generation(&mut self) {
        let _start_gate = self
            .command_start_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.input_generation = self.input_generation.wrapping_add(1);
        self.shared_input_generation
            .store(self.input_generation, std::sync::atomic::Ordering::Release);
    }

    /// Retire every snippet form opened so far (WX-1230E-01): call it when
    /// the user's pause is applied (also a pause already followed by a
    /// resume). Taken under the start gate, so a form action either started
    /// before the pause was applied or observes the new epoch and is
    /// refused. Internal pauses (profile routing, a profile switch) do not
    /// call it: a form's own focus excursion can cause those, and a revoked
    /// form never becomes valid again.
    pub fn revoke_open_forms(&mut self) {
        let _start_gate = self
            .command_start_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.form_authorization
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// A pending undo is valid only immediately after the expansion it would
    /// revert, with no other event in between. Undo survives only if the key
    /// event is the undo chord itself; any other key (navigation, text,
    /// application shortcuts, ...) invalidates it because the cursor position
    /// may have changed.
    fn invalidate_undo_unless_undo_chord(&mut self, event: &InputEvent) {
        let chord = match event {
            InputEvent::Key(chord) => Some(chord),
            _ => None,
        };
        self.invalidate_undo_unless_chord_option(chord);
    }

    fn invalidate_undo_unless_chord(&mut self, chord: &crate::KeyChord) {
        self.invalidate_undo_unless_chord_option(Some(chord));
    }

    fn invalidate_undo_unless_chord_option(&mut self, chord: Option<&crate::KeyChord>) {
        if chord.is_some_and(|chord| self.is_undo_chord(chord)) {
            return;
        }
        self.clear_undo_state();
    }

    fn on_backspace(&mut self) {
        self.bump_generation();
        if self.buffer.is_empty() && self.after_delivered_key {
            // This deletes the Enter or Tab itself, so the cursor is back
            // behind text that is no longer known. An ordinary empty buffer
            // stays a start of input: clearing a field often presses
            // Backspace once too often.
            self.buffer_truncated = true;
        }
        // All active input paths forward one Backspace per deleted grapheme
        // cluster (the input-method route derives its byte deletion from
        // surrounding text). Keep matcher state aligned with the document,
        // including decomposed accents and emoji sequences.
        // The cluster starts at the last character recorded as starting one
        // when it was typed. Segmenting the retained text again could split
        // a cluster whose start was evicted (half a flag pair) and leave a
        // deleted character behind. If no retained character starts a
        // cluster, the whole buffer belongs to the deleted one.
        let scalar_count = self
            .grapheme_starts
            .iter()
            .rposition(|starts| *starts)
            .map_or(self.buffer.len(), |start| self.buffer.len() - start);
        for _ in 0..scalar_count {
            self.pop_buffered_back();
        }
    }

    /// Whether the character just appended to the buffer begins an extended
    /// grapheme cluster, given everything buffered before it. Two ASCII
    /// scalars are separate clusters except CR LF; anything else is
    /// segmented from a bounded suffix, then the whole buffer if the rules
    /// need more. When the needed context was evicted or never seen (text
    /// before a replacement or reset), the answer is unknown and counts as
    /// no boundary, except that a first character after unknown text is
    /// refused only if it can never start a cluster.
    pub(super) fn last_buffered_starts_grapheme(&self) -> bool {
        let len = self.buffer.len();
        let Some(&current) = self.buffer.back() else {
            return true;
        };
        if len == 1 {
            return !self.buffer_truncated || starts_grapheme_after_unknown_text(current);
        }
        let previous = self.buffer[len - 2];
        if previous.is_ascii() && current.is_ascii() {
            return !(previous == '\r' && current == '\n');
        }
        // Between two regional indicators the boundary depends on the parity
        // of the whole run, which may extend into evicted text: use the
        // count kept as they were typed (still the run before `current`).
        if super::is_regional_indicator(previous) && super::is_regional_indicator(current) {
            return self.regional_indicator_run.is_some_and(|run| run % 2 == 0);
        }
        // Text before the buffer exists but is unknown once it was evicted:
        // place the buffer after a gap so that a rule needing it asks for
        // more context instead of treating the front as the start of text.
        let gap = if self.buffer_truncated { 4 } else { 0 };
        let total = self.buffered_bytes + gap;
        let offset = total - current.len_utf8();
        let chunk_start = len.saturating_sub(GRAPHEME_CHUNK_CHARS);
        let chunk_start_byte = total - self.buffer_range_byte_len(chunk_start, len);
        let chunk = Zeroizing::new(self.buffer_range_string(chunk_start, len));
        match GraphemeCursor::new(offset, total, true).is_boundary(&chunk, chunk_start_byte) {
            Ok(boundary) => return boundary,
            Err(_) if chunk_start == 0 => return false,
            Err(_) => {}
        }
        let whole = Zeroizing::new(self.buffer.iter().collect::<String>());
        GraphemeCursor::new(offset, total, true)
            .is_boundary(&whole, gap)
            .unwrap_or(false)
    }

    fn buffer_range_string(&self, start: usize, end: usize) -> String {
        let mut text = String::with_capacity(self.buffer_range_byte_len(start, end));
        for index in start..end {
            text.push(self.buffer[index]);
        }
        text
    }

    fn buffer_range_byte_len(&self, start: usize, end: usize) -> usize {
        (start..end)
            .map(|index| self.buffer[index].len_utf8())
            .sum()
    }

    pub(super) fn on_reset(&mut self) {
        self.bump_generation();
        self.clear_buffer();
    }

    fn on_focus_changed(&mut self, sensitive: bool) {
        self.bump_generation();
        self.sensitive_focus = sensitive;
        self.clear_buffer();
    }

    fn on_composition_changed(&mut self, active: bool) {
        self.bump_generation();
        self.composition_active = active;
        self.clear_buffer();
    }

    fn on_pause_changed(&mut self, paused: bool) {
        self.bump_generation();
        self.user_paused = paused;
        self.clear_buffer();
    }

    /// Whether the suffix already in the buffer must be taken as a match now
    /// that `character` has been typed but not yet appended.
    ///
    /// This is the "a longer trigger could still have followed, but did not"
    /// case: `:a` matches only once the next character rules out `:address`.
    /// Returns the configured expansion and the matched suffix length.
    fn match_completed_by(&mut self, character: char) -> Option<(usize, usize)> {
        // A trigger completed before eligibility last changed must have been
        // allowed when it was typed, too.
        let typed_under = self.eligibility_when_typed.take();
        let suffix = self
            .find_match_suffix_typed_under(typed_under.as_ref())
            .filter(|suffix| !self.suffix_is_restored_reservation(suffix.raw_length))?;
        let config_index = self
            .validated
            .effective_triggers
            .get(suffix.index)
            .map(|(index, _)| *index)?;
        // The configured trigger is the lowercase form. With propagate_case
        // the pending suffix may instead be `:A` or `:AB`, so continuation is
        // checked against the text the user actually typed -- that is the
        // string present in the forward trie, not the generated sibling. The
        // suffix is read straight out of the rolling buffer; collecting it
        // into a `String` first cost one allocation per keystroke.
        let can_continue = if suffix.uses_normalized_scratch {
            self.matcher.can_continue_where(
                self.match_scratch
                    .normalized
                    .iter()
                    .skip(
                        self.match_scratch
                            .normalized
                            .len()
                            .saturating_sub(suffix.normalized_length),
                    )
                    .copied(),
                character,
                self.eligible_triggers.as_ref(),
            )
        } else {
            self.matcher.can_continue_where(
                self.buffer
                    .iter()
                    .skip(self.buffer.len().saturating_sub(suffix.raw_length))
                    .copied(),
                character,
                self.eligible_triggers.as_ref(),
            )
        };
        if can_continue {
            return None;
        }
        let match_mode = self.config.expansion[config_index].match_mode;
        if match_mode == MatchMode::WordBoundary
            && matching::continues_word_after(self.buffer.back().copied(), character)
        {
            return None;
        }
        Some((config_index, suffix.raw_length))
    }

    /// A literal trigger that settled on this keystroke, or else a regex
    /// trigger matching the end of the buffer. A literal trigger that is
    /// still waiting (a longer trigger or a word boundary could follow) does
    /// not hold back a regex trigger that matches now.
    fn settled_match(&mut self) -> SettledMatch {
        match self.settled_literal_match() {
            SettledMatch::Continue => match self.regex_match() {
                Some((config_index, length)) => SettledMatch::Take {
                    config_index,
                    length,
                },
                None => SettledMatch::Continue,
            },
            settled => settled,
        }
    }

    /// The one regex trigger that matches a suffix of the buffer and may
    /// fire here; none if several do. Its named groups are left in
    /// `regex_captures` for the replacement to read.
    fn regex_match(&mut self) -> Option<(usize, usize)> {
        if self.literal_triggers_only {
            return None;
        }
        let triggers = std::sync::Arc::clone(self.validated.regex_triggers.as_ref()?);
        let text = Zeroizing::new(self.buffer.iter().collect::<String>());
        let found = triggers.find(&text, |config_index, start| {
            let length = text[start..].chars().count();
            // A match that begins at the oldest retained character might
            // have begun earlier, in evicted text: fail closed, as
            // word-boundary triggers do.
            let may_begin_in_evicted_text = start == 0 && self.buffer_truncated;
            // As for literal triggers, a match must not begin inside a
            // grapheme cluster (`💻` at the end of `👩‍💻`).
            let on_boundary = self
                .grapheme_starts
                .get(text[..start].chars().count())
                .copied()
                .unwrap_or(false);
            on_boundary
                && !may_begin_in_evicted_text
                && !self.suffix_is_restored_reservation(length)
                && self.match_allowed(config_index, length)
        })?;
        let length = text[found.start..].chars().count();
        self.regex_captures = std::sync::Arc::new(found.captures);
        Some((found.config_index, length))
    }

    /// Whether the buffer, with `character` already appended, now ends in a
    /// complete literal trigger that nothing can extend. Only triggers the
    /// focused window allows are considered. One it does not allow leaves the
    /// buffer alone, so a global trigger this text begins (";he" of
    /// ";hello") still matches, and cannot complete on a later keystroke if
    /// the window comes to allow it (see `eligibility_when_typed`).
    fn settled_literal_match(&mut self) -> SettledMatch {
        match self.find_match_suffix() {
            Some(suffix) => self.settle_suffix(suffix),
            None => SettledMatch::Continue,
        }
    }

    fn settle_suffix(&mut self, suffix: MatchSuffix) -> SettledMatch {
        let Some(config_index) = self
            .validated
            .effective_triggers
            .get(suffix.index)
            .map(|(index, _)| *index)
        else {
            return SettledMatch::Stale;
        };
        let has_continuation = if suffix.uses_normalized_scratch {
            self.matcher.has_continuation_where(
                self.match_scratch
                    .normalized
                    .iter()
                    .skip(
                        self.match_scratch
                            .normalized
                            .len()
                            .saturating_sub(suffix.normalized_length),
                    )
                    .copied(),
                self.eligible_triggers.as_ref(),
            )
        } else {
            self.matcher.has_continuation_where(
                self.buffer
                    .iter()
                    .skip(self.buffer.len().saturating_sub(suffix.raw_length))
                    .copied(),
                self.eligible_triggers.as_ref(),
            )
        };
        if has_continuation {
            return SettledMatch::Continue;
        }
        if self.config.expansion[config_index].match_mode == MatchMode::WordBoundary {
            // A word-boundary trigger waits for its boundary character, which
            // arrives through `match_completed_by` on a later keystroke.
            return SettledMatch::Continue;
        }
        SettledMatch::Take {
            config_index,
            length: suffix.raw_length,
        }
    }

    /// Find a trigger suffix in NFC form while retaining the corresponding
    /// raw scalar length. NFC input takes the allocation-free trie path; other
    /// buffers need a normalized view of the trailing graphemes and a map
    /// back to their source positions.
    ///
    /// A match must start on a grapheme boundary: a trigger matching the
    /// end of a larger cluster (`💻` in `👩‍💻`, or a combining mark) is
    /// refused, since replacing it would either split the cluster or erase
    /// the part before it. A shorter trigger that starts on a boundary still
    /// matches.
    fn find_match_suffix(&mut self) -> Option<MatchSuffix> {
        self.find_match_suffix_typed_under(None)
    }

    /// [`Self::find_match_suffix`], also requiring the trigger to be allowed
    /// by `typed_under`, the eligibility the buffered text was typed under
    /// (`Some(None)` allows every trigger).
    fn find_match_suffix_typed_under(
        &mut self,
        typed_under: Option<&Option<crate::EligibleTriggers>>,
    ) -> Option<MatchSuffix> {
        let allowed_when_typed = |index: usize| {
            typed_under
                .and_then(Option::as_ref)
                .is_none_or(|eligible| eligible.allows(index))
        };
        self.match_scratch.clear();
        // The quick check proves almost all text is NFC without composing
        // it. `No` and `Maybe` take the bounded normalized path below, which
        // is also correct for text that turns out to be NFC already.
        if self.non_ascii_buffer_chars == 0
            || unicode_normalization::is_nfc_quick(self.buffer.iter().copied())
                == unicode_normalization::IsNormalized::Yes
        {
            let starts = &self.grapheme_starts;
            let (index, length) = self.matcher.find_suffix_accepting(
                self.buffer.iter().rev().copied(),
                self.eligible_triggers.as_ref(),
                |index, length| allowed_when_typed(index) && starts[starts.len() - length],
            )?;
            return Some(MatchSuffix {
                index,
                raw_length: length,
                uses_normalized_scratch: false,
                normalized_length: length,
            });
        }

        // Normalize whole graphemes from the end, and only as many as the
        // longest trigger can consume; earlier text cannot affect the match.
        // Reverse segmentation still sees the full buffer as context.
        let limit = self.matcher.max_trigger_chars();
        self.match_scratch.raw.reserve(self.buffered_bytes);
        self.match_scratch.raw.extend(self.buffer.iter());
        self.match_scratch.normalized.reserve(limit);
        self.match_scratch.source_starts.reserve(limit);
        let mut raw_end = self.buffer.len();
        for grapheme in self.match_scratch.raw.graphemes(true).rev() {
            if self.match_scratch.normalized.len() >= limit {
                break;
            }
            let raw_start = raw_end - grapheme.chars().count();
            let cluster_start = self.match_scratch.normalized.len();
            self.match_scratch.normalized.extend(grapheme.nfc());
            self.match_scratch.normalized[cluster_start..].reverse();
            self.match_scratch
                .source_starts
                .resize(self.match_scratch.normalized.len(), raw_start);
            raw_end = raw_start;
        }
        self.match_scratch.normalized.reverse();
        self.match_scratch.source_starts.reverse();
        // Each normalized scalar maps to the start of its source grapheme,
        // so a match starting inside a cluster shares that start with the
        // scalar before it. Segmenting only the retained text can split a
        // cluster whose start was evicted, so the source position must also
        // have begun a cluster when it was typed.
        let typed_starts = &self.grapheme_starts;
        let starts = &self.match_scratch.source_starts;
        let (index, length) = self.matcher.find_suffix_accepting(
            self.match_scratch.normalized.iter().rev().copied(),
            self.eligible_triggers.as_ref(),
            |index, length| {
                let start = starts.len() - length;
                let on_boundary = (start == 0 || starts[start - 1] != starts[start])
                    && typed_starts[starts[start]];
                allowed_when_typed(index) && on_boundary
            },
        )?;
        let normalized_start = self.match_scratch.normalized.len().checked_sub(length)?;
        let raw_start = *self.match_scratch.source_starts.get(normalized_start)?;
        Some(MatchSuffix {
            index,
            raw_length: self.buffer.len().saturating_sub(raw_start),
            uses_normalized_scratch: true,
            normalized_length: length,
        })
    }

    fn on_window_changed(&mut self, window: Option<super::WindowContext>) {
        if same_focus_target(self.current_window.as_ref(), window.as_ref()) {
            // Trackers republish unchanged focus: a tracker that keeps
            // failing to connect reports "no window" on every retry, and an
            // application retitles its window while the user types. Neither
            // moves focus (the focus witness does not count them either), so
            // keep the typed context and pending work and only refresh the
            // title for `title_contains:` filters.
            self.set_window_context(window);
            return;
        }
        self.bump_generation();
        // The text in the buffer belongs to the previously-focused
        // application. Text expansion state must be scoped to the focused
        // window, not to the desktop session. Even if app_filter would
        // correctly re-evaluate against the new window, the physical
        // characters in the buffer are from the old application and must not
        // be used to compute replacements for the new one. This prevents
        // cross-window trigger matches that can cause unrelated text deletion.
        self.set_window_context(window);
        self.clear_buffer();
    }
}

/// Whether `current` begins a grapheme cluster after some unknown text:
/// refused only for a scalar that never starts a cluster on its own (a
/// combining mark, a joiner, a spacing mark).
fn starts_grapheme_after_unknown_text(current: char) -> bool {
    if current.is_ascii() {
        return true;
    }
    let mut pair = String::with_capacity(1 + current.len_utf8());
    pair.push('a');
    pair.push(current);
    GraphemeCursor::new(1, pair.len(), true)
        .is_boundary(&pair, 0)
        .unwrap_or(false)
}

/// Whether two focus snapshots certainly name the same target: both "no
/// window", or the same application and the same exact window instance.
/// Anything less certain (no instance ID to compare) counts as a change.
fn same_focus_target(
    current: Option<&super::WindowContext>,
    update: Option<&super::WindowContext>,
) -> bool {
    match (current, update) {
        (None, None) => true,
        (Some(current), Some(update)) => {
            current.app_id == update.app_id
                && current
                    .instance_id
                    .as_deref()
                    .is_some_and(|instance| !instance.is_empty())
                && current.instance_id == update.instance_id
        }
        _ => false,
    }
}

impl ExpansionEngine {
    pub(super) fn process_internal_into(
        &mut self,
        event: InputEvent,
        results: &mut Vec<ExpansionResult>,
    ) {
        self.process_event_into::<ImmediateProcessor>(event, results);
    }

    pub(super) fn process_deferred_internal_into(
        &mut self,
        event: InputEvent,
        results: &mut Vec<PendingExpansionResult>,
    ) {
        self.process_event_into::<DeferredProcessor>(event, results);
    }

    fn process_event_into<P: MatchProcessor>(
        &mut self,
        event: InputEvent,
        results: &mut Vec<P::Output>,
    ) {
        self.expire_command_cache();
        results.clear();
        if self.backend_policy_blocked {
            // Keep target and privacy state current while refusing to buffer
            // text or recognize triggers on a route disallowed by policy.
            self.on_reset();
            match event {
                InputEvent::Text(mut text) => text.zeroize(),
                InputEvent::WindowChanged(window) => self.set_window_context(window),
                InputEvent::FocusChanged { sensitive } => self.sensitive_focus = sensitive,
                InputEvent::CompositionChanged { active } => self.composition_active = active,
                _ => {}
            }
            return;
        }
        P::before_event(self);
        self.invalidate_undo_unless_undo_chord(&event);
        match event {
            InputEvent::Key(_) => {
                self.note_key_event();
            }
            InputEvent::TextChar(character) => {
                let mut encoded = [0; 4];
                self.process_text_contents::<P>(character.encode_utf8(&mut encoded), results)
            }
            InputEvent::Text(mut text) => {
                self.process_text_contents::<P>(&text, results);
                text.zeroize();
            }
            InputEvent::Delimiter(character) => {
                // Encode into a stack buffer and pass the borrowed text to
                // the common scanner, avoiding a one-character String and a
                // recursive event dispatch.
                let mut encoded = [0; 4];
                self.process_text_contents::<P>(character.encode_utf8(&mut encoded), results)
            }
            InputEvent::Backspace => {
                self.on_backspace();
            }
            InputEvent::EndOfInput => {
                self.bump_generation();
                let typed_under = self.eligibility_when_typed.take();
                let result = self
                    .find_match_suffix_typed_under(typed_under.as_ref())
                    .filter(|suffix| !self.suffix_is_restored_reservation(suffix.raw_length))
                    .and_then(|suffix| {
                        self.validated
                            .effective_triggers
                            .get(suffix.index)
                            .map(|(index, _)| *index)
                            .and_then(|config_index| {
                                P::take(self, config_index, suffix.raw_length, None)
                            })
                    });
                self.clear_buffer();
                if let Some(output) = result {
                    results.push(P::finish_end_of_input(self, output));
                }
            }
            InputEvent::Reset => {
                self.on_reset();
            }
            InputEvent::FocusChanged { sensitive } => {
                self.on_focus_changed(sensitive);
            }
            InputEvent::CompositionChanged { active } => {
                self.on_composition_changed(active);
            }
            InputEvent::PauseChanged(paused) => {
                self.on_pause_changed(paused);
            }
            InputEvent::WindowChanged(window) => {
                self.on_window_changed(window);
            }
        }
    }

    fn process_text_event_into<P: MatchProcessor>(
        &mut self,
        text: &str,
        results: &mut Vec<P::Output>,
    ) {
        self.expire_command_cache();
        results.clear();
        P::before_event(self);
        self.clear_undo_state();
        self.process_text_contents::<P>(text, results);
    }

    fn process_text_contents<P: MatchProcessor>(
        &mut self,
        text: &str,
        results: &mut Vec<P::Output>,
    ) {
        let mut result_bytes = 0usize;
        if !self.is_capture_enabled() {
            return;
        }
        for (index, character) in text.chars().enumerate() {
            if index > 0 {
                P::before_character(self);
            }
            // A later scalar in the same text event invalidates undo for
            // earlier matches, with policy-specific metadata handled here.
            if !results.is_empty() {
                P::invalidate_outputs(self, results);
            }
            self.bump_generation();
            if self.reinsert_terminators && acts_when_delivered(character) {
                // The application already received this key: a terminal
                // ran the line, a chat sent the message, Tab completed a
                // word or moved focus. Erasing now would act on whatever
                // that left, so nothing matches on it in any match mode
                // (literal or regex). The text before it may now be a
                // submitted line or another field, so nothing after it may
                // match across it either, and Backspace cannot bring it
                // back. A cleared buffer is a known start of input, so a
                // word-boundary trigger typed next still matches, unless
                // Backspace deletes this key first (see `on_backspace`).
                self.clear_buffer();
                self.after_delivered_key = true;
                continue;
            }
            let mut completed = false;
            let mut caret_moved = false;
            if let Some((config_index, length)) = self.match_completed_by(character) {
                let taken = P::take(self, config_index, length, Some(character));
                // Taking a match empties the buffer, also when its output
                // comes later (a queued command).
                completed = self.buffer.is_empty();
                if let Some(output) = taken {
                    caret_moved = P::moves_caret(&output);
                    let bytes = P::output_bytes(&output);
                    if results.len() >= MAX_RESULTS_PER_EVENT
                        || result_bytes.saturating_add(bytes) > MAX_RESULT_BYTES_PER_EVENT
                    {
                        self.discard_after_result_limit();
                        break;
                    }
                    result_bytes = result_bytes.saturating_add(bytes);
                    results.push(output);
                }
            }
            if results.len() >= MAX_RESULTS_PER_EVENT {
                self.discard_after_result_limit();
                break;
            }
            if caret_moved {
                // The character now follows the caret instead.
                continue;
            }
            self.push_buffered(character);
            if completed {
                // One key, one replacement. This character may be a trigger
                // itself, but a second replacement would erase at a caret
                // the first may have moved, or before a command's output
                // arrived. It stays in the buffer, so the next key can
                // still complete it.
                self.maybe_prefetch_clipboard();
                continue;
            }
            match self.settled_match() {
                SettledMatch::Continue => self.maybe_prefetch_clipboard(),
                SettledMatch::Stale => {
                    self.clear_buffer();
                    continue;
                }
                SettledMatch::Take {
                    config_index,
                    length,
                } => {
                    let taken = P::take(self, config_index, length, None);
                    // The replacement has rendered; captured text must not
                    // outlive it.
                    self.regex_captures = Default::default();
                    let refused = taken.is_none();
                    if let Some(output) = taken {
                        let bytes = P::output_bytes(&output);
                        if result_bytes.saturating_add(bytes) > MAX_RESULT_BYTES_PER_EVENT {
                            self.discard_after_result_limit();
                            break;
                        }
                        result_bytes = result_bytes.saturating_add(bytes);
                        results.push(output);
                    }
                    // Do not allow a replacement to combine with following
                    // input and accidentally trigger again.
                    // Taking it did so already; clearing again would count
                    // as a change of context.
                    if refused {
                        self.consume_matched_text();
                    }
                }
            }
        }
    }

    /// Stop matching for the rest of an event that exceeded its result
    /// budget. The skipped text is still in the document but must not
    /// complete a trigger later, so it is dropped like evicted context: a
    /// word-boundary trigger typed next cannot match as if it began the input.
    fn discard_after_result_limit(&mut self) {
        self.clear_buffer();
        self.buffer_truncated = true;
    }
}

/// Keys that do something in the application beyond inserting text (Enter
/// runs or sends, Tab completes or moves focus). When the source has already
/// delivered such a key, it must not complete a trigger.
pub(super) fn acts_when_delivered(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\t')
}

#[cfg(test)]
mod focus_transition_model_tests {
    use super::*;
    use crate::{Config, WindowContext};

    #[derive(Clone, Copy, Debug)]
    enum FocusEvent {
        TargetA,
        RetitleA,
        TargetB,
        UnknownTargetA,
        NoWindow,
    }

    impl FocusEvent {
        fn snapshot(self) -> Option<WindowContext> {
            match self {
                Self::TargetA => Some(window("app.a", Some("window-a"), "A")),
                Self::RetitleA => Some(window("app.a", Some("window-a"), "A retitled")),
                Self::TargetB => Some(window("app.b", Some("window-b"), "B")),
                Self::UnknownTargetA => Some(window("app.a", None, "A, identity unavailable")),
                Self::NoWindow => None,
            }
        }
    }

    fn window(app_id: &str, instance_id: Option<&str>, title: &str) -> WindowContext {
        WindowContext {
            app_id: Some(app_id.to_owned()),
            title: Some(title.to_owned()),
            instance_id: instance_id.map(str::to_owned),
        }
    }

    // This is the contract independently stated in the state-machine model:
    // only two snapshots naming the same app and nonempty exact instance are
    // certainly the same target. Missing identity fails closed.
    fn model_same_target(current: Option<&WindowContext>, update: Option<&WindowContext>) -> bool {
        match (current, update) {
            (None, None) => true,
            (Some(current), Some(update)) => {
                current.app_id == update.app_id
                    && current
                        .instance_id
                        .as_deref()
                        .is_some_and(|id| !id.is_empty())
                    && current.instance_id == update.instance_id
            }
            _ => false,
        }
    }

    fn check_sequence(events: &[FocusEvent]) {
        let mut engine = ExpansionEngine::new(
            Config::parse(
                r#"
                [[expansion]]
                trigger = ":abc"
                replacement = "safe"
                "#,
            )
            .expect("valid model configuration"),
        )
        .expect("valid engine");
        let mut modeled_focus: Option<WindowContext> = None;

        for event in events {
            // Create buffered text owned by the current focus identity.
            engine.process(InputEvent::Reset);
            engine.process(InputEvent::Text(":ab".into()));
            assert_eq!(engine.buffer.len(), 3, "precondition for {event:?}");

            let update = event.snapshot();
            let same_target = model_same_target(modeled_focus.as_ref(), update.as_ref());
            let generation_before = engine.input_generation;
            engine.process(InputEvent::WindowChanged(update.clone()));

            assert_eq!(
                engine.input_generation,
                generation_before + u64::from(!same_target),
                "focus generation violated the model at {event:?} in {events:?}"
            );
            assert_eq!(
                engine.buffer.len(),
                if same_target { 3 } else { 0 },
                "buffer crossed an identity boundary at {event:?} in {events:?}"
            );
            modeled_focus = update;
        }
    }

    #[test]
    fn generated_focus_histories_match_identity_and_buffer_invariants() {
        fn generate(prefix: &mut Vec<FocusEvent>, remaining: usize) {
            check_sequence(prefix);
            if remaining == 0 {
                return;
            }
            for event in [
                FocusEvent::TargetA,
                FocusEvent::RetitleA,
                FocusEvent::TargetB,
                FocusEvent::UnknownTargetA,
                FocusEvent::NoWindow,
            ] {
                prefix.push(event);
                generate(prefix, remaining - 1);
                prefix.pop();
            }
        }

        // 3,906 histories, including A→B→A, unknown identity, title refresh,
        // and repeated no-window reports. Sequence generation is deterministic
        // so a failure is reproducible without relying on a random seed.
        generate(&mut Vec::new(), 5);
    }
}
