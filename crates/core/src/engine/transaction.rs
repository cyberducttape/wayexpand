//! Undo transaction and deferred command state management.
//!
//! Handles undo history, deferred match reservations, and transaction tracking
//! for expansion results that need to maintain undo semantics across async completion.

use super::{ExpansionEngine, ExpansionResult};
use crate::{InjectorCapabilities, InjectorError, OutputProgress, SensitiveText, TextInjector};

/// Result of the multi-stage output transaction.
///
/// Failures are separated by what can safely be inferred about their effect.
/// A `NotApplied` result is necessary but not sufficient for retry: callers
/// must also establish that the original target context remains valid. An
/// uncertain acknowledgement from an atomic protocol is non-replayable, even
/// though the protocol itself cannot have applied only part of the
/// replacement. `Applied` means the backend acknowledged its operation; it
/// does not prove that the target application rendered the expected text.
/// That evidence is reported separately as `application_result = "unverified"`
/// until a client-level confirmation mechanism exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransactionOutcome {
    Applied,
    /// The full replacement was transferred through the clipboard, but the
    /// protocol cannot verify which client consumed it. This is acknowledged
    /// and non-retryable, but is not evidence of a partial write.
    ClipboardTransferObserved,
    /// Complete transfer observed, but cursor placement was skipped because
    /// the protocol cannot identify which client consumed the clipboard.
    ClipboardTransferObservedCursorUnplaced,
    AppliedWithCursorPositionFailure {
        source: InjectorError,
    },
    NotApplied {
        source: InjectorError,
    },
    UnknownApplicationOutcome {
        source: InjectorError,
    },
    UnknownPartialFailure {
        source: InjectorError,
    },
}

/// Ordered, content-free phases of one replacement attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionPhase {
    Prepared,
    Validated,
    Applying,
    Committed,
    Failed,
    Uncertain,
}

impl TransactionPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Validated => "validated",
            Self::Applying => "applying",
            Self::Committed => "committed",
            Self::Failed => "failed",
            Self::Uncertain => "uncertain",
        }
    }
}

/// Outcome plus its validated lifecycle journal. The phases are deliberately
/// separate from backend error text so callers can expose diagnostics without
/// recording typed or replacement content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionReport {
    pub outcome: TransactionOutcome,
    pub phases: Vec<TransactionPhase>,
    pub progress: OutputProgress,
}

struct TransactionJournal {
    phases: Vec<TransactionPhase>,
}

impl TransactionJournal {
    fn prepared() -> Self {
        Self {
            phases: vec![TransactionPhase::Prepared],
        }
    }

    fn advance(&mut self, next: TransactionPhase) {
        let current = *self.phases.last().expect("journal always starts prepared");
        let valid = matches!(
            (current, next),
            (
                TransactionPhase::Prepared,
                TransactionPhase::Validated | TransactionPhase::Failed
            ) | (
                TransactionPhase::Validated,
                TransactionPhase::Applying | TransactionPhase::Failed
            ) | (
                TransactionPhase::Applying,
                TransactionPhase::Committed
                    | TransactionPhase::Failed
                    | TransactionPhase::Uncertain
            )
        );
        assert!(
            valid,
            "invalid output transaction transition: {current:?} -> {next:?}"
        );
        self.phases.push(next);
    }

    fn finish(
        mut self,
        outcome: TransactionOutcome,
        progress: OutputProgress,
    ) -> TransactionReport {
        let terminal = match outcome {
            TransactionOutcome::Applied
            | TransactionOutcome::ClipboardTransferObserved
            | TransactionOutcome::ClipboardTransferObservedCursorUnplaced
            | TransactionOutcome::AppliedWithCursorPositionFailure { .. } => {
                TransactionPhase::Committed
            }
            TransactionOutcome::NotApplied { .. } => TransactionPhase::Failed,
            TransactionOutcome::UnknownApplicationOutcome { .. }
            | TransactionOutcome::UnknownPartialFailure { .. } => TransactionPhase::Uncertain,
        };
        self.advance(terminal);
        TransactionReport {
            outcome,
            phases: self.phases,
            progress,
        }
    }
}

impl TransactionOutcome {
    /// Whether the engine can safely restore the pending trigger or undo
    /// record and let the user retry. This is deliberately narrower than
    /// `retryable()` on the underlying error: only an explicit acknowledgement
    /// that no output started makes replay safe.
    pub fn is_safe_to_retry(&self) -> bool {
        matches!(self, Self::NotApplied { .. })
    }

    /// Whether the output backend acknowledged the transaction. This is not
    /// a claim that the target application contains the expected text.
    pub fn is_output_acknowledged(&self) -> bool {
        matches!(
            self,
            Self::Applied
                | Self::ClipboardTransferObserved
                | Self::ClipboardTransferObservedCursorUnplaced
                | Self::AppliedWithCursorPositionFailure { .. }
        )
    }

    /// Compatibility alias for [`Self::is_output_acknowledged`]. This does
    /// not prove the application changed its document.
    #[deprecated(
        note = "use is_output_acknowledged; backend acknowledgment is not application verification"
    )]
    pub fn is_applied(&self) -> bool {
        self.is_output_acknowledged()
    }

    pub fn source(&self) -> Option<&InjectorError> {
        match self {
            Self::Applied
            | Self::ClipboardTransferObserved
            | Self::ClipboardTransferObservedCursorUnplaced => None,
            Self::AppliedWithCursorPositionFailure { source }
            | Self::UnknownApplicationOutcome { source }
            | Self::NotApplied { source }
            | Self::UnknownPartialFailure { source } => Some(source),
        }
    }
}

impl std::fmt::Display for TransactionOutcome {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Applied => {
                formatter.write_str("output acknowledged; application text unverified")
            }
            Self::ClipboardTransferObserved => formatter.write_str(
                "complete clipboard transfer observed; consuming application unverified; inspect before retrying",
            ),
            Self::ClipboardTransferObservedCursorUnplaced => formatter.write_str(
                "complete clipboard transfer observed; consuming application unverified; cursor placement was skipped; inspect before retrying",
            ),
            Self::AppliedWithCursorPositionFailure { source } => {
                write!(
                    formatter,
                    "output acknowledged, but cursor repositioning failed; application text unverified: {source}"
                )
            }
            Self::NotApplied { source } => write!(formatter, "transaction not applied: {source}"),
            Self::UnknownPartialFailure { source } => {
                write!(formatter, "transaction may be partially applied: {source}")
            }
            Self::UnknownApplicationOutcome { source } => {
                write!(formatter, "replacement outcome is unknown: {source}")
            }
        }
    }
}

impl std::error::Error for TransactionOutcome {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source().map(|source| source as &dyn std::error::Error)
    }
}

/// Return the exact `(restore, erase)` strings for an expansion's undo
/// transaction.
///
/// A non-exclusive word-boundary match has already delivered its terminating
/// character to the application. Since `apply` replaces that character along
/// with the trigger, undo must include it as well.
pub(super) fn transaction_texts(
    restore: &str,
    replacement: &str,
    reinsert_after: Option<char>,
) -> (String, String) {
    let mut restore_text = restore.to_owned();
    let mut replacement_text = replacement.to_owned();
    if let Some(character) = reinsert_after {
        restore_text.push(character);
        replacement_text.push(character);
    }
    (restore_text, replacement_text)
}

/// Why an output route cannot type a replacement exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteLimit {
    /// More characters than the route accepts.
    TooLong { chars: usize, max: usize },
    /// A character outside ASCII on a keyboard route that does not check
    /// text against the active layout. `position` counts characters from 1.
    Unicode { character: char, position: usize },
    /// The cursor must move back, and the route cannot move it.
    CursorMove,
}

impl RouteLimit {
    /// The refusal message. It names no replacement content, so it is safe
    /// for logs.
    pub fn message(self, insertion_mode: &str) -> String {
        match self {
            Self::TooLong { chars, max } => {
                // Keystroke typing is limited by the user's
                // `keystroke_max_chars` setting rather than by the protocol,
                // so say how to raise it.
                let hint = if insertion_mode.contains("keysym") {
                    " (raise keystroke_max_chars to allow longer keystroke typing)"
                } else {
                    ""
                };
                format!(
                    "replacement requires {chars} characters but {insertion_mode} supports at most {max}{hint}"
                )
            }
            Self::Unicode { .. } => {
                format!("replacement contains Unicode that {insertion_mode} cannot guarantee")
            }
            Self::CursorMove => format!(
                "replacement requests cursor repositioning but {insertion_mode} does not support it"
            ),
        }
    }
}

/// The first reason `capabilities` cannot type `insert` (plus a reinserted
/// delimiter) exactly, or `None` when it can. This is the check made before
/// anything is typed, shared with `explain`.
pub fn route_limit(
    capabilities: &InjectorCapabilities,
    insert: &str,
    reinsert_after: Option<char>,
    cursor_offset: Option<usize>,
) -> Option<RouteLimit> {
    let trailing_chars = usize::from(reinsert_after.is_some());
    let output_chars = insert.chars().count() + trailing_chars;
    if capabilities.max_text_chars > 0 && output_chars > capabilities.max_text_chars {
        return Some(RouteLimit::TooLong {
            chars: output_chars,
            max: capabilities.max_text_chars,
        });
    }
    // A layout-checked route has already verified every character against
    // the active keymap in preflight; only an unchecked route is held to
    // ASCII.
    if !capabilities.full_unicode && !capabilities.layout_checked_text {
        if let Some((index, character)) = insert
            .chars()
            .chain(reinsert_after)
            .enumerate()
            .find(|(_, character)| !character.is_ascii())
        {
            return Some(RouteLimit::Unicode {
                character,
                position: index + 1,
            });
        }
    }
    // Mirror apply(): an offset that resolves to zero never moves the
    // cursor, so it must not be rejected on backends without that support.
    let cursor_move = cursor_offset
        .map(|offset| offset.saturating_add(trailing_chars))
        .is_some_and(|offset| offset > 0);
    if cursor_move && !capabilities.cursor_reposition {
        return Some(RouteLimit::CursorMove);
    }
    None
}

impl ExpansionEngine {
    fn classify_replace_failure<I: TextInjector + ?Sized>(
        injector: &I,
        source: InjectorError,
    ) -> TransactionOutcome {
        let progress = injector.output_progress();
        if progress.erased_units > 0 || progress.inserted_units > 0 {
            // A refusal message can also occur after trigger deletion, such
            // as a focus checkpoint stopping terminal paste before Ctrl+Shift+V.
            // Confirmed progress takes precedence over message text.
            TransactionOutcome::UnknownPartialFailure { source }
        } else {
            let atomic = injector.capabilities().has_atomic_replacement_contract();
            if source.is_pre_output_refusal()
                || (atomic && !injector.replace_error_may_have_applied())
            {
                TransactionOutcome::NotApplied { source }
            } else if atomic {
                TransactionOutcome::UnknownApplicationOutcome { source }
            } else {
                TransactionOutcome::UnknownPartialFailure { source }
            }
        }
    }

    fn preflight_output<I: TextInjector + ?Sized>(
        injector: &mut I,
        result: &ExpansionResult,
    ) -> Result<(), InjectorError> {
        let mut capabilities = injector.capabilities();
        // Checked first and before anything is typed, so a refusal is a clean
        // "not applied" rather than an uncertain partial write.
        let erases = !result.matched_text.is_empty() || result.reinsert_after.is_some();
        injector.admit(erases)?;
        let preflight_owned = result.reinsert_after.map(|character| {
            let mut text = String::with_capacity(result.insert.len() + character.len_utf8());
            text.push_str(&result.insert);
            text.push(character);
            SensitiveText::from(text)
        });
        let preflight_text = preflight_owned
            .as_ref()
            .map_or_else(|| result.insert.as_str(), SensitiveText::as_str);
        // A formatted snippet the injector will paste is not typed, so the
        // typing limits below do not apply to it.
        let rich_paste = match result.insert.html() {
            Some(html) => injector.preflight_rich(preflight_text, html)?,
            None => false,
        };
        if rich_paste {
            capabilities.max_text_chars = 0;
            capabilities.full_unicode = true;
            capabilities.clipboard_assisted_replace = true;
        }
        let replacement_chars =
            result.insert.chars().count() + usize::from(result.reinsert_after.is_some());
        let configured_limit = crate::keystroke_max_chars();
        let output_limit = if capabilities.max_text_chars == 0 {
            configured_limit
        } else {
            configured_limit.min(capabilities.max_text_chars)
        };
        if erases
            && !capabilities.has_atomic_replacement_contract()
            && !capabilities.clipboard_assisted_replace
            && replacement_chars > output_limit
        {
            return Err(InjectorError {
                backend: injector.name(),
                message: format!(
                    "automatic non-atomic replacement is limited to the configured {} characters; use Quick Picker clipboard/manual paste or an atomic route for longer text",
                    output_limit
                ),
                retryable: false,
            });
        }
        if result.insert.html().is_none() {
            injector.preflight_text(preflight_text)?;
        }
        match route_limit(
            &capabilities,
            &result.insert,
            result.reinsert_after,
            result.cursor_offset,
        ) {
            None => {}
            Some(limit) => {
                return Err(InjectorError {
                    backend: injector.name(),
                    message: limit.message(capabilities.insertion_mode),
                    retryable: false,
                })
            }
        }
        Ok(())
    }

    /// Apply an expansion as one backend transaction, including optional
    /// delimiter reinsertion and cursor repositioning.
    pub fn apply<I: TextInjector + ?Sized>(
        injector: &mut I,
        result: &ExpansionResult,
    ) -> TransactionOutcome {
        Self::apply_with_report(injector, result).outcome
    }

    /// Apply a replacement and retain its state transitions for diagnostics.
    pub fn apply_with_report<I: TextInjector + ?Sized>(
        injector: &mut I,
        result: &ExpansionResult,
    ) -> TransactionReport {
        injector.reset_output_progress();
        let mut journal = TransactionJournal::prepared();
        if let Err(source) = Self::preflight_output(injector, result) {
            return journal.finish(
                TransactionOutcome::NotApplied { source },
                injector.output_progress(),
            );
        }
        journal.advance(TransactionPhase::Validated);
        journal.advance(TransactionPhase::Applying);
        // Only a match that has to carry a terminating character through needs
        // new strings. The common case borrows the result directly rather than
        // copying the matched text and the whole replacement on every
        // expansion just to hand out references to the copies.
        if let Some(html) = result.insert.html() {
            // Characters folded in after the trigger, and a carried
            // terminator, follow the snippet in both versions.
            let mut tail = zeroize::Zeroizing::new(String::new());
            tail.push_str(&result.insert[result.replacement_text().len()..]);
            tail.extend(result.reinsert_after);
            let mut erase = SensitiveText::from(result.matched_text.as_str().to_owned());
            let mut insert = SensitiveText::from(result.insert.as_str().to_owned());
            let mut rich = SensitiveText::from(html.to_owned());
            rich.push_str(&zeroize::Zeroizing::new(escape_html(&tail)));
            if let Some(character) = result.reinsert_after {
                erase.push(character);
                insert.push(character);
            }
            if let Err(source) = injector.replace_rich(
                erase.as_str(),
                insert.as_str(),
                rich.as_str(),
                result.insert.clipboard_content_class(),
            ) {
                let outcome = Self::classify_replace_failure(injector, source);
                return journal.finish(outcome, injector.output_progress());
            }
        } else {
            match result.reinsert_after {
                None => {
                    if let Err(source) = injector.replace_classified(
                        &result.matched_text,
                        &result.insert,
                        result.insert.clipboard_content_class(),
                    ) {
                        let outcome = Self::classify_replace_failure(injector, source);
                        return journal.finish(outcome, injector.output_progress());
                    }
                }
                Some(character) => {
                    let mut erase =
                        String::with_capacity(result.matched_text.len() + character.len_utf8());
                    erase.push_str(&result.matched_text);
                    erase.push(character);
                    let mut insert =
                        String::with_capacity(result.insert.len() + character.len_utf8());
                    insert.push_str(&result.insert);
                    insert.push(character);
                    let erase = SensitiveText::from(erase);
                    let insert = SensitiveText::from(insert);
                    if let Err(source) = injector.replace_classified(
                        erase.as_str(),
                        insert.as_str(),
                        result.insert.clipboard_content_class(),
                    ) {
                        let outcome = Self::classify_replace_failure(injector, source);
                        return journal.finish(outcome, injector.output_progress());
                    }
                }
            }
        }
        let delivery = injector.replacement_delivery();
        let trailing_offset = usize::from(result.reinsert_after.is_some());
        let cursor_offset = result
            .cursor_offset
            .map(|offset| offset.saturating_add(trailing_offset))
            .filter(|offset| *offset > 0);
        if delivery == crate::ReplacementDelivery::ClipboardTransferObserved
            && cursor_offset.is_some()
        {
            return journal.finish(
                TransactionOutcome::ClipboardTransferObservedCursorUnplaced,
                injector.output_progress(),
            );
        }
        if let Some(offset) = cursor_offset {
            if let Err(source) = injector.move_cursor_left(offset) {
                return journal.finish(
                    TransactionOutcome::AppliedWithCursorPositionFailure { source },
                    injector.output_progress(),
                );
            }
        }
        let outcome = match delivery {
            crate::ReplacementDelivery::Acknowledged => TransactionOutcome::Applied,
            crate::ReplacementDelivery::ClipboardTransferObserved => {
                TransactionOutcome::ClipboardTransferObserved
            }
        };
        journal.finish(outcome, injector.output_progress())
    }
}

/// Escape text for inclusion in an HTML fragment.
fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\n' => escaped.push_str("<br>"),
            '\t' => escaped.push_str("&#9;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod journal_tests {
    use super::*;

    fn error() -> InjectorError {
        InjectorError {
            backend: "test",
            message: "simulated".into(),
            retryable: true,
        }
    }

    #[test]
    fn layout_checked_routes_are_not_limited_to_ascii() {
        let unchecked = InjectorCapabilities::default();
        assert!(matches!(
            route_limit(&unchecked, "grüße", None, None),
            Some(RouteLimit::Unicode {
                character: 'ü',
                position: 3
            })
        ));
        assert!(matches!(
            route_limit(&unchecked, "привет", None, None),
            Some(RouteLimit::Unicode { .. })
        ));
        // The backend's preflight checks each character against the active
        // keymap, so the route limit does not second-guess it.
        let checked = InjectorCapabilities {
            layout_checked_text: true,
            ..InjectorCapabilities::default()
        };
        assert_eq!(route_limit(&checked, "grüße", None, None), None);
        assert_eq!(route_limit(&checked, "привет", Some('!'), None), None);
        // Length limits still apply.
        let paced = InjectorCapabilities {
            max_text_chars: 3,
            ..checked
        };
        assert!(matches!(
            route_limit(&paced, "grüße", None, None),
            Some(RouteLimit::TooLong { .. })
        ));
    }

    #[test]
    fn only_a_known_not_applied_outcome_is_safe_to_retry() {
        let outcomes = [
            TransactionOutcome::Applied,
            TransactionOutcome::AppliedWithCursorPositionFailure { source: error() },
            TransactionOutcome::NotApplied { source: error() },
            TransactionOutcome::UnknownApplicationOutcome { source: error() },
            TransactionOutcome::UnknownPartialFailure { source: error() },
        ];

        for outcome in outcomes {
            assert_eq!(
                outcome.is_safe_to_retry(),
                matches!(outcome, TransactionOutcome::NotApplied { .. }),
                "retry safety must not be inferred from acknowledgement or error retryability"
            );
        }
    }

    #[test]
    fn acknowledged_output_display_does_not_claim_application_verification() {
        assert_eq!(
            TransactionOutcome::Applied.to_string(),
            "output acknowledged; application text unverified"
        );
        let cursor_failure =
            TransactionOutcome::AppliedWithCursorPositionFailure { source: error() }.to_string();
        assert!(cursor_failure.contains("output acknowledged"));
        assert!(cursor_failure.contains("application text unverified"));
        assert!(!cursor_failure.contains("replacement applied"));
    }

    #[test]
    fn terminal_phases_distinguish_commit_failure_and_uncertainty() {
        let mut committed = TransactionJournal::prepared();
        committed.advance(TransactionPhase::Validated);
        committed.advance(TransactionPhase::Applying);
        assert_eq!(
            committed
                .finish(TransactionOutcome::Applied, OutputProgress::default())
                .phases,
            vec![
                TransactionPhase::Prepared,
                TransactionPhase::Validated,
                TransactionPhase::Applying,
                TransactionPhase::Committed,
            ]
        );

        let mut failed = TransactionJournal::prepared();
        failed.advance(TransactionPhase::Validated);
        failed.advance(TransactionPhase::Applying);
        assert_eq!(
            failed
                .finish(
                    TransactionOutcome::NotApplied { source: error() },
                    OutputProgress::default()
                )
                .phases
                .last(),
            Some(&TransactionPhase::Failed)
        );

        let mut uncertain = TransactionJournal::prepared();
        uncertain.advance(TransactionPhase::Validated);
        uncertain.advance(TransactionPhase::Applying);
        let report = uncertain.finish(
            TransactionOutcome::UnknownPartialFailure { source: error() },
            OutputProgress::default(),
        );
        assert_eq!(report.phases.last(), Some(&TransactionPhase::Uncertain));
        assert!(!report.phases.contains(&TransactionPhase::Committed));
    }

    #[test]
    fn preflight_failure_cannot_enter_the_applying_phase() {
        let report = TransactionJournal::prepared().finish(
            TransactionOutcome::NotApplied { source: error() },
            OutputProgress::default(),
        );
        assert_eq!(
            report.phases,
            vec![TransactionPhase::Prepared, TransactionPhase::Failed]
        );
    }
}
