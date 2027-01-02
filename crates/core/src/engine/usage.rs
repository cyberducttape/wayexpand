//! Settling applied output.
//!
//! A host may report the outcome of a deferred result more than once, or after
//! later input. The first report settles it; further ones change nothing: by
//! then the matcher buffer, the undo record and the statistics describe newer
//! text. Results without a reservation (synchronous matches, explicit inserts
//! and undo) carry no identity. Their host applies them at once and commits
//! each exactly once, before it feeds the engine any further input.

use super::*;

impl ExpansionEngine {
    /// Forget the deferred trigger reservation after an output transaction
    /// whose effect is uncertain. The trigger may already have been replaced
    /// in the focused application, so restoring it before the next input
    /// event could replay the expansion into that application a second time.
    /// Clear its provisional undo record as well: output was not verified, so
    /// a later undo must not erase unrelated target text. This does not
    /// record usage or create undo state.
    pub fn discard_deferred_result(&mut self, result: &ExpansionResult) {
        let reserved = match result.reservation.map(|id| self.settle(id)) {
            Some(Settlement::Reserved(reserved)) => reserved,
            // Anything may have been typed, and nothing says where.
            Some(Settlement::Released) => {
                self.discard_undo();
                self.consume_matched_text();
                return;
            }
            Some(Settlement::Repeated) | None => return,
        };
        self.discard_undo();
        // Whether the folded keys or the caret are where they would be after
        // the replacement is as uncertain as the replacement itself.
        if reserved.buffer_epoch == self.buffer_epoch
            && (result.folded_suffix_chars > 0 || result.moves_caret())
        {
            self.consume_matched_text();
        }
    }

    /// Commit undo state after the host has verified the replacement in the
    /// target application. Backend acknowledgment alone is insufficient;
    /// callers that only know output was emitted must use
    /// [`Self::commit_emitted_unverified_expansion`].
    pub fn commit_applied_expansion(&mut self, result: &ExpansionResult) {
        let Some(placed) = self.settle_context(result) else {
            return;
        };
        self.record_usage(result);
        if placed
            && result.undoable
            && result.cursor_offset.is_none()
            && self.validated.undo_chord.is_some()
        {
            self.clear_undo_state();
            self.last_expansion = Some(transaction::transaction_texts(
                &result.matched_text,
                &result.insert,
                result.reinsert_after,
            ));
        } else {
            // The document changed in a way this output cannot undo (for
            // example a `{{cursor}}` snippet inserted from the picker, with
            // no typed key to invalidate the record). An older record would
            // erase text around the moved caret.
            self.clear_undo_state();
        }
    }

    /// Finish an output whose backend acknowledged emission but cannot verify
    /// that the application changed its document. Count the emitted
    /// expansion for usage reporting, release its deferred matcher state, and
    /// clear any older undo record because the document may now differ from
    /// the text that record describes. Never create undo state from an
    /// unverified application result.
    pub fn commit_emitted_unverified_expansion(&mut self, result: &ExpansionResult) {
        if self.settle_context(result).is_none() {
            return;
        }
        self.record_usage(result);
        self.discard_undo();
    }

    /// Release the match and bring the buffer in line with the document.
    /// `None` if the match already had an outcome; otherwise whether the
    /// output is known to stand where the match was.
    ///
    /// `{{cursor}}` put the caret inside the replacement: a delimiter typed
    /// after the trigger no longer precedes it, and must not become part of
    /// the next trigger or its erasure. An inserted snippet (the picker,
    /// `wayexpand insert`) replaces nothing, so it stands between what was
    /// typed before it and what is typed next. Keys a host folded into the
    /// result never reached the matcher, but they now precede the caret.
    fn settle_context(&mut self, result: &ExpansionResult) -> Option<bool> {
        let reserved = match result.reservation.map(|id| self.settle(id)) {
            None => None,
            Some(Settlement::Reserved(reserved)) => Some(reserved),
            Some(Settlement::Released) => {
                self.consume_matched_text();
                return Some(false);
            }
            Some(Settlement::Repeated) => return None,
        };
        if result.moves_caret() || result.matched_text.is_empty() {
            self.consume_matched_text();
        } else if result.folded_suffix_chars > 0
            && reserved.is_some_and(|reserved| reserved.buffer_epoch == self.buffer_epoch)
        {
            let start = result
                .matched_text
                .char_indices()
                .rev()
                .nth(result.folded_suffix_chars - 1)
                .map_or(0, |(index, _)| index);
            self.consume_matched_text();
            self.restore_buffered(&result.matched_text[start..]);
        }
        Some(true)
    }

    /// Collect applied-expansion events for local usage statistics. Hosts
    /// that never collect them lose only the oldest beyond a small bound.
    pub fn drain_usage_events(&mut self) -> Vec<crate::UsageEvent> {
        self.usage_events
            .drain(..)
            .map(|(_, event)| event)
            .collect()
    }

    /// Drain applied-expansion events with their process-local ordering keys.
    /// Used by hosts that need an exact boundary for a concurrent clear.
    pub fn drain_usage_events_sequenced(&mut self) -> Vec<(u64, crate::UsageEvent)> {
        self.usage_events.drain(..).collect()
    }

    /// Return and reset usage events evicted from the bounded engine buffer.
    pub fn take_dropped_usage_event_count(&mut self) -> u64 {
        std::mem::take(&mut self.usage_events_dropped)
    }

    fn record_usage(&mut self, result: &ExpansionResult) {
        const MAX_PENDING_USAGE_EVENTS: usize = 1024;
        if !self.config.settings.usage_stats {
            return;
        }
        if result.snippet_id.is_empty() {
            return;
        }
        if self.usage_events.len() >= MAX_PENDING_USAGE_EVENTS {
            self.usage_events.pop_front();
            self.usage_events_dropped = self.usage_events_dropped.saturating_add(1);
        }
        let sequence = crate::usage::next_usage_event_sequence();
        self.usage_events.push_back((
            sequence,
            crate::UsageEvent {
                snippet_id: result.snippet_id.to_string(),
                typed_chars: result.matched_text.chars().count(),
                inserted_chars: result.insert.chars().count(),
                unix_timestamp: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_secs()),
            },
        ));
    }
}
