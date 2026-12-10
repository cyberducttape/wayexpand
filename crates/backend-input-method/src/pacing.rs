//! One `zwp_input_method_v2.commit` per compositor `done`.
//!
//! A commit carries the serial of the last `done` the input method saw, and
//! wlroots compositors (Sway) discard a commit whose serial is stale. Each
//! commit makes the text-input client answer with new state, which advances
//! the compositor's serial. So several commits sent in a burst on one serial
//! (typed keys replayed after the matcher, then a replacement) lose all but
//! the first few, silently, while the daemon counts them as delivered.
//!
//! The pacer holds text and deletions produced while a commit is still
//! unanswered and releases them, coalesced, after the next `done`, so each
//! commit carries a fresh serial. A client that never answers (some report
//! no surrounding text) is not waited for beyond [`ACK_WAIT`]: without a new
//! `done` the compositor's serial has not moved, so the old one is still
//! valid.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

/// How long a sent commit counts as unanswered.
pub(crate) const ACK_WAIT: Duration = Duration::from_millis(50);

/// How long after its last commit the input method keeps reading the
/// client's reports before it decides that the field does not end with a
/// trigger it committed itself. A commit whose answer is later than
/// [`ACK_WAIT`] lets the next `done` (which may answer an older commit) be
/// taken as its answer, so the client's latest report can lag behind the
/// text the input method has sent.
pub(crate) const REPORT_GRACE: Duration = Duration::from_millis(500);

/// Output held back until the compositor answers the previous commit.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PacedOp {
    Commit(Zeroizing<String>),
    Delete { before: u32, after: u32 },
}

/// What one commit sends. The protocol applies the deletion before the
/// committed text, so a group is an optional deletion followed by text.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct CommitGroup {
    pub(crate) delete: Option<(u32, u32)>,
    pub(crate) text: Option<Zeroizing<String>>,
}

#[derive(Debug, Default)]
pub(crate) struct CommitPacer {
    awaiting_since: Option<Instant>,
    last_sent: Option<Instant>,
    queue: VecDeque<PacedOp>,
}

impl CommitPacer {
    /// Whether a commit is unanswered at `now`.
    pub(crate) fn awaiting(&self, now: Instant) -> bool {
        self.awaiting_since
            .is_some_and(|since| now.saturating_duration_since(since) < ACK_WAIT)
    }

    /// Whether new output must wait: a commit is unanswered, or earlier
    /// output is already waiting (order must be kept).
    pub(crate) fn must_queue(&self, now: Instant) -> bool {
        !self.queue.is_empty() || self.awaiting(now)
    }

    pub(crate) fn push(&mut self, op: PacedOp) {
        if let (Some(PacedOp::Commit(queued)), PacedOp::Commit(text)) = (self.queue.back_mut(), &op)
        {
            queued.push_str(text);
            return;
        }
        self.queue.push_back(op);
    }

    pub(crate) fn queued(&self) -> impl Iterator<Item = &PacedOp> {
        self.queue.iter()
    }

    pub(crate) fn has_queued(&self) -> bool {
        !self.queue.is_empty()
    }

    pub(crate) fn note_sent(&mut self, now: Instant) {
        self.awaiting_since = Some(now);
        self.last_sent = Some(now);
    }

    /// Until when a client report may still lag behind sent output: the
    /// last commit plus [`REPORT_GRACE`]. `None` once output was discarded
    /// at a focus boundary, or if nothing was sent yet.
    pub(crate) fn report_deadline(&self) -> Option<Instant> {
        self.last_sent.map(|sent| sent + REPORT_GRACE)
    }

    /// The compositor sent `done`: the serial is fresh again.
    pub(crate) fn note_done(&mut self) {
        self.awaiting_since = None;
    }

    /// The next group to send, if nothing is unanswered at `now`.
    pub(crate) fn next_group(&mut self, now: Instant) -> Option<CommitGroup> {
        if self.awaiting(now) || self.queue.is_empty() {
            return None;
        }
        let mut group = CommitGroup::default();
        if let Some(PacedOp::Delete { before, after }) = self.queue.front() {
            group.delete = Some((*before, *after));
            self.queue.pop_front();
        }
        if let Some(PacedOp::Commit(_)) = self.queue.front() {
            if let Some(PacedOp::Commit(text)) = self.queue.pop_front() {
                group.text = Some(text);
            }
        }
        Some(group)
    }

    /// How much longer the unanswered commit is waited for at `now`.
    pub(crate) fn wait_remaining(&self, now: Instant) -> Option<Duration> {
        self.awaiting_since
            .map(|since| (since + ACK_WAIT).saturating_duration_since(now))
            .filter(|remaining| !remaining.is_zero())
    }

    /// When waiting output may be sent even without an answer.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        if self.queue.is_empty() {
            return None;
        }
        self.awaiting_since.map(|since| since + ACK_WAIT)
    }

    /// Drop waiting output at a focus boundary; it was typed for the old
    /// field. Returns how many queued operations were discarded.
    pub(crate) fn discard(&mut self) -> usize {
        let discarded = self.queue.len();
        self.queue.clear();
        self.awaiting_since = None;
        self.last_sent = None;
        discarded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> PacedOp {
        PacedOp::Commit(Zeroizing::new(value.into()))
    }

    #[test]
    fn a_burst_becomes_one_commit_after_the_answer() {
        let start = Instant::now();
        let mut pacer = CommitPacer::default();
        assert!(!pacer.must_queue(start), "first output goes out directly");
        pacer.note_sent(start);
        for key in ["t", "w", " "] {
            assert!(pacer.must_queue(start));
            pacer.push(text(key));
        }
        assert_eq!(pacer.next_group(start), None, "still unanswered");
        pacer.note_done();
        let group = pacer.next_group(start).expect("released after done");
        assert_eq!(group.delete, None);
        assert_eq!(group.text.as_deref().map(String::as_str), Some("tw "));
        assert!(!pacer.has_queued());
    }

    #[test]
    fn a_deletion_after_text_waits_for_its_own_commit() {
        let start = Instant::now();
        let mut pacer = CommitPacer::default();
        pacer.note_sent(start);
        pacer.push(text("ab"));
        pacer.push(PacedOp::Delete {
            before: 1,
            after: 0,
        });
        pacer.push(text("c"));
        pacer.note_done();
        let first = pacer.next_group(start).unwrap();
        assert_eq!(
            (first.delete, first.text.as_deref().map(String::as_str)),
            (None, Some("ab"))
        );
        pacer.note_sent(start);
        assert_eq!(pacer.next_group(start), None);
        pacer.note_done();
        let second = pacer.next_group(start).unwrap();
        assert_eq!(
            (second.delete, second.text.as_deref().map(String::as_str)),
            (Some((1, 0)), Some("c"))
        );
    }

    #[test]
    fn an_unanswering_client_is_not_waited_for_beyond_the_bound() {
        let start = Instant::now();
        let mut pacer = CommitPacer::default();
        pacer.note_sent(start);
        pacer.push(text("x"));
        assert_eq!(pacer.deadline(), Some(start + ACK_WAIT));
        assert_eq!(pacer.next_group(start + ACK_WAIT / 2), None);
        let later = start + ACK_WAIT;
        assert!(pacer.next_group(later).is_some());
        assert!(!pacer.must_queue(later + ACK_WAIT));
    }

    #[test]
    fn focus_boundaries_drop_waiting_output() {
        let start = Instant::now();
        let mut pacer = CommitPacer::default();
        pacer.note_sent(start);
        pacer.push(text("secret"));
        assert_eq!(pacer.discard(), 1);
        assert!(!pacer.must_queue(start));
        assert_eq!(pacer.deadline(), None);
    }
}
