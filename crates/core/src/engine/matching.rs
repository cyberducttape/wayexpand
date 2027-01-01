//! Trigger matching and expansion planning.
//!
//! Handles pattern matching against the input buffer, match plan generation,
//! and policy application for deciding whether and how to execute expansions.

#[cfg(test)]
use std::borrow::Cow;
use std::sync::Arc;

use unicode_general_category::{get_general_category, GeneralCategory};
use unicode_segmentation::UnicodeSegmentation;
use zeroize::Zeroizing;

use super::{input_generation_matches, ExpansionEngine, MatchPlan, SensitiveText};
use crate::config::capitalize_first_letter;
use crate::{AppFilter, ExpansionConfig, MatchMode};

#[derive(Debug, Clone)]
pub(super) struct GlobPattern {
    tokens: Vec<GlobToken>,
}

#[derive(Debug, Clone, Copy)]
enum GlobToken {
    Literal(char),
    Any,
    Star,
}

impl GlobPattern {
    pub(super) fn compile(pattern: &str) -> Self {
        Self {
            tokens: pattern
                .chars()
                .map(|character| match character {
                    '?' => GlobToken::Any,
                    '*' => GlobToken::Star,
                    character => GlobToken::Literal(character),
                })
                .collect(),
        }
    }

    pub(super) fn matches(&self, value: &str) -> bool {
        // Match Unicode scalar values rather than UTF-8 bytes. In particular,
        // `?` consumes one Rust `char` (Unicode scalar value), not one byte or
        // one grapheme cluster. `Chars` is clonable, so wildcard backtracking
        // can retain a position without allocating a character vector.
        let mut value = value.chars();
        let mut pattern_index = 0;
        let mut star = None;
        let mut star_value = None;

        while let Some(value_character) = value.clone().next() {
            match self.tokens.get(pattern_index) {
                Some(GlobToken::Star) => {
                    // Record the backtrack point without consuming input, so
                    // `*` can match the empty string (`*foo` matches `foo`).
                    star = Some(pattern_index);
                    pattern_index += 1;
                    star_value = Some(value.clone());
                }
                Some(GlobToken::Literal(character)) if *character == value_character => {
                    pattern_index += 1;
                    value.next();
                }
                Some(GlobToken::Any) => {
                    pattern_index += 1;
                    value.next();
                }
                _ => {
                    let (Some(star_index), Some(star_position)) = (star, star_value.as_mut())
                    else {
                        return false;
                    };
                    pattern_index = star_index + 1;
                    star_position.next();
                    value = star_position.clone();
                }
            }
        }

        while pattern_index < self.tokens.len()
            && matches!(self.tokens[pattern_index], GlobToken::Star)
        {
            pattern_index += 1;
        }
        pattern_index == self.tokens.len()
    }
}

/// Whether two app-ID glob patterns can match the same non-reserved app ID.
/// Uses the same `*`/`?` scalar semantics as `GlobPattern::matches` and a
/// bounded product traversal of both wildcard automata.
pub(crate) fn app_id_globs_overlap(left: &str, right: &str) -> bool {
    use std::collections::{HashSet, VecDeque};

    const RESERVED: [&str; 2] = [
        crate::PROCESS_EXECUTABLE_APP_ID_PREFIX,
        crate::PROCESS_NAME_APP_ID_PREFIX,
    ];
    #[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
    struct State {
        left: usize,
        right: usize,
        prefix: u16,
        nonempty: bool,
    }

    fn prefix_after(prefix: u16, character: char) -> u16 {
        if prefix <= 1 {
            return prefix;
        }
        let state = prefix - 2;
        let length = usize::from(state / 4);
        let mask = (state % 4) as u8;
        let mut next_mask = 0_u8;
        let mut completed = false;
        for (index, candidate) in RESERVED.iter().enumerate() {
            if mask & (1 << index) != 0 && candidate.chars().nth(length) == Some(character) {
                if candidate.chars().count() == length + 1 {
                    completed = true;
                } else {
                    next_mask |= 1 << index;
                }
            }
        }
        if completed {
            1
        } else if next_mask == 0 {
            0
        } else {
            2 + ((length + 1) as u16) * 4 + u16::from(next_mask)
        }
    }

    fn token_accepts_any(token: GlobToken) -> bool {
        matches!(token, GlobToken::Any | GlobToken::Star)
    }

    let left = GlobPattern::compile(left);
    let right = GlobPattern::compile(right);
    let mut queue = VecDeque::from([State {
        left: 0,
        right: 0,
        prefix: 2 + 3,
        nonempty: false,
    }]);
    let mut seen = HashSet::new();
    while let Some(state) = queue.pop_front() {
        if !seen.insert(state) {
            continue;
        }
        if state.left == left.tokens.len()
            && state.right == right.tokens.len()
            && state.nonempty
            && state.prefix != 1
        {
            return true;
        }
        if matches!(left.tokens.get(state.left), Some(GlobToken::Star)) {
            queue.push_back(State {
                left: state.left + 1,
                ..state
            });
        }
        if matches!(right.tokens.get(state.right), Some(GlobToken::Star)) {
            queue.push_back(State {
                right: state.right + 1,
                ..state
            });
        }

        let (Some(left_token), Some(right_token)) = (
            left.tokens.get(state.left).copied(),
            right.tokens.get(state.right).copied(),
        ) else {
            continue;
        };
        let left_any = token_accepts_any(left_token);
        let right_any = token_accepts_any(right_token);
        let choices: Vec<char> = match (left_token, right_token) {
            (GlobToken::Literal(a), GlobToken::Literal(b)) if a == b => vec![a],
            (GlobToken::Literal(_), GlobToken::Literal(_)) => continue,
            (GlobToken::Literal(character), _) if right_any => vec![character],
            (_, GlobToken::Literal(character)) if left_any => vec![character],
            _ if left_any && right_any => {
                let mut choices = vec!['\u{1}'];
                if state.prefix > 1 {
                    let encoded = state.prefix - 2;
                    let length = usize::from(encoded / 4);
                    let mask = (encoded % 4) as u8;
                    for (index, candidate) in RESERVED.iter().enumerate() {
                        if mask & (1 << index) != 0 {
                            if let Some(next) = candidate.chars().nth(length) {
                                choices.push(next);
                            }
                        }
                    }
                }
                choices.sort_unstable();
                choices.dedup();
                choices
            }
            _ => continue,
        };
        for character in choices {
            queue.push_back(State {
                left: if matches!(left_token, GlobToken::Star) {
                    state.left
                } else {
                    state.left + 1
                },
                right: if matches!(right_token, GlobToken::Star) {
                    state.right
                } else {
                    state.right + 1
                },
                prefix: prefix_after(state.prefix, character),
                nonempty: true,
            });
        }
    }
    false
}

#[cfg(test)]
fn glob_matches(pattern: &str, value: &str) -> bool {
    GlobPattern::compile(pattern).matches(value)
}

pub(crate) fn app_id_glob_matches(pattern: &str, value: &str) -> bool {
    GlobPattern::compile(pattern).matches(value)
}

pub(super) fn is_word_character(character: char) -> bool {
    character.is_alphanumeric()
        || character == '_'
        || matches!(
            get_general_category(character),
            GeneralCategory::NonspacingMark
                | GeneralCategory::SpacingMark
                | GeneralCategory::EnclosingMark
                | GeneralCategory::Format
        )
}

fn is_apostrophe(character: char) -> bool {
    matches!(character, '\'' | '\u{2019}' | '\u{02bc}')
}

/// Whether `character` continues a word at the edge of `preceding`.
/// Combining/format characters are continuations even though they are not
/// alphanumeric themselves; apostrophes continue a word only after one.
pub(super) fn continues_word_after(preceding: Option<char>, character: char) -> bool {
    is_word_character(character)
        || (preceding.is_some_and(is_word_character) && is_apostrophe(character))
}

/// Recases a rendered replacement to match the casing pattern of the typed
/// trigger when `propagate_case` is enabled.
#[cfg(test)]
pub(super) fn apply_case_style<'a>(typed: &str, text: Cow<'a, str>) -> Cow<'a, str> {
    match CaseStyle::classify(typed) {
        CaseStyle::Lower | CaseStyle::Mixed => text,
        CaseStyle::Upper => Cow::Owned(text.to_uppercase()),
        CaseStyle::Title => Cow::Owned(capitalize_first_letter(&text)),
    }
}

/// Apply case propagation to an owned sensitive output without allowing an
/// intermediate plaintext `String` to be dropped unwiped.
pub(super) fn apply_case_style_sensitive(typed: &str, text: SensitiveText) -> SensitiveText {
    match CaseStyle::classify(typed) {
        CaseStyle::Lower | CaseStyle::Mixed => text,
        CaseStyle::Upper => {
            let transformed = text.to_uppercase();
            drop(text);
            transformed.into()
        }
        CaseStyle::Title => {
            let transformed = capitalize_first_letter(&text);
            drop(text);
            transformed.into()
        }
    }
}

/// [`apply_case_style_sensitive`] for text with a `{{cursor}}` position,
/// given in grapheme clusters from the end. Recasing can change how many
/// clusters follow the cursor (`ß` becomes `SS`), so the distance is counted
/// again in the recased text.
pub(super) fn apply_case_style_with_cursor(
    typed: &str,
    text: SensitiveText,
    cursor_offset: Option<usize>,
) -> (SensitiveText, Option<usize>) {
    let moved = cursor_offset.map(|offset| {
        let tail_bytes: usize = text.graphemes(true).rev().take(offset).map(str::len).sum();
        let (head, tail) = text.split_at(text.len() - tail_bytes);
        let recased = match CaseStyle::classify(typed) {
            CaseStyle::Upper => Zeroizing::new(tail.to_uppercase()),
            // Only the first letter changes, and only if the cursor is
            // before it.
            CaseStyle::Title if !head.chars().any(char::is_alphabetic) => {
                Zeroizing::new(capitalize_first_letter(tail))
            }
            _ => return offset,
        };
        recased.graphemes(true).count()
    });
    (apply_case_style_sensitive(typed, text), moved)
}

/// The text a `propagate_case` snippet inserts when its trigger was typed as
/// `typed`, for a form's preview.
pub fn recase_like_trigger(typed: &str, text: String) -> String {
    apply_case_style_sensitive(typed, text.into()).into_string()
}

/// The casing shape of the alphabetic characters in a typed trigger.
///
/// Mixed-case names are deliberately kept unchanged: a trigger such as
/// `iPhone` or `PowerShell` does not communicate a reliable recasing rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaseStyle {
    Lower,
    Upper,
    Title,
    Mixed,
}

impl CaseStyle {
    fn classify(value: &str) -> Self {
        let mut first = None;
        let mut letter_count = 0usize;
        let mut all_lowercase = true;
        let mut all_uppercase = true;
        let mut remaining_lowercase = true;
        for character in value.chars().filter(|character| character.is_alphabetic()) {
            if first.is_none() {
                first = Some(character);
            } else {
                remaining_lowercase &= character.is_lowercase();
            }
            letter_count += 1;
            all_lowercase &= character.is_lowercase();
            all_uppercase &= character.is_uppercase();
        }
        let Some(first) = first else {
            return Self::Mixed;
        };
        if all_lowercase {
            return Self::Lower;
        }
        if all_uppercase {
            // Preserve the historic one-letter behavior: `:A` is treated as
            // a capitalized trigger rather than an all-caps word.
            return if letter_count == 1 {
                Self::Title
            } else {
                Self::Upper
            };
        }
        if first.is_uppercase() && remaining_lowercase {
            Self::Title
        } else {
            Self::Mixed
        }
    }
}

#[cfg(test)]
mod case_style_tests {
    use super::{apply_case_style, CaseStyle};
    use std::borrow::Cow;

    #[test]
    fn classifies_simple_case_shapes() {
        assert_eq!(CaseStyle::classify(":sig"), CaseStyle::Lower);
        assert_eq!(CaseStyle::classify(":SIG"), CaseStyle::Upper);
        assert_eq!(CaseStyle::classify(":Sig"), CaseStyle::Title);
        assert_eq!(CaseStyle::classify(":A"), CaseStyle::Title);
    }

    #[test]
    fn leaves_mixed_case_names_unclassified() {
        for trigger in ["iPhone", "GitHub", "PowerShell", "eBay", "LaTeX"] {
            assert_eq!(CaseStyle::classify(trigger), CaseStyle::Mixed, "{trigger}");
            assert_eq!(
                apply_case_style(trigger, Cow::Borrowed("replacement")),
                "replacement"
            );
        }
    }

    #[test]
    fn unchanged_case_preserves_borrowed_and_owned_replacements() {
        let borrowed = String::from("replacement");
        let borrowed_ptr = borrowed.as_ptr();
        let result = apply_case_style(":sig", Cow::Borrowed(&borrowed));
        assert!(
            matches!(result, Cow::Borrowed(value) if std::ptr::eq(value.as_ptr(), borrowed_ptr))
        );

        let owned = String::from("replacement");
        let owned_ptr = owned.as_ptr();
        let result = apply_case_style(":sig", Cow::Owned(owned));
        assert!(matches!(result, Cow::Owned(value) if std::ptr::eq(value.as_ptr(), owned_ptr)));
    }

    #[test]
    fn recasing_owns_only_the_transformed_replacement() {
        let uppercase = apply_case_style(":SIG", Cow::Borrowed("regards"));
        assert!(matches!(uppercase, Cow::Owned(value) if value == "REGARDS"));
        let title = apply_case_style(":Sig", Cow::Borrowed("regards"));
        assert!(matches!(title, Cow::Owned(value) if value == "Regards"));
    }
}

impl ExpansionEngine {
    /// Whether a match may proceed, judged before any side effect. The plan is
    /// borrowed and the answer is a plain yes/no: an earlier signature took the
    /// plan by value and handed it back, which forced every caller to deep-copy
    /// a plan (three `String`s and the command `Arc`) on each match only to
    /// throw the copy away.
    pub(super) fn preflight_allows(&self, plan: &MatchPlan) -> bool {
        if plan
            .command
            .as_deref()
            .is_some_and(|command| self.command_execution_disabled(command))
        {
            return false;
        }
        !self.user_paused && !self.sensitive_focus
    }

    /// Whether command output produced after the match may still be injected.
    ///
    /// `generation` is the input generation the command was queued against.
    /// The session must not have entered a paused or sensitive state while the
    /// command was running, and the output must fit the configured limit.
    pub(super) fn postflight_allows(&self, generation: u64, output: &str) -> bool {
        let max_size = self.config.organization.max_replacement_size;
        if max_size > 0 && output.len() > max_size {
            return false;
        }
        if !input_generation_matches(generation, self.input_generation) {
            return false;
        }
        !self.sensitive_focus && !self.user_paused
    }

    /// Build the side-effect-free plan shared by immediate and deferred paths.
    pub(super) fn take_match_plan(
        &self,
        config_index: usize,
        length: usize,
        terminating_char: Option<char>,
    ) -> Option<MatchPlan> {
        if !self.match_allowed(config_index, length) {
            return None;
        }
        let expansion = &self.config.expansion[config_index];
        let compiled = &self.validated.compiled_expansions[config_index];
        let form = self
            .validated
            .form_fields
            .get(config_index)
            .cloned()
            .flatten();
        let form_template = (form.is_some() && expansion.command.is_none())
            .then(|| Arc::clone(&compiled.replacement));
        let (mut replacement_text, cursor_offset) = if expansion.command.is_some() || form.is_some()
        {
            // Command or form rendering supplies the replacement later;
            // retaining the configured source here would copy an unused
            // string. Form sources are retained by Arc below.
            (SensitiveText::default(), None)
        } else {
            let (rendered, cursor_offset) = self.render_replacement(config_index).ok()?;
            (rendered, cursor_offset)
        };
        let clipboard_class = compiled.template_dependencies.clipboard_class;
        replacement_text.set_clipboard_content_class(clipboard_class);
        replacement_text.set_html(compiled.html.clone());
        let start = self.buffer.len().saturating_sub(length);
        let matched_text: String = self.buffer.iter().skip(start).collect();
        Some(MatchPlan {
            snippet_id: Arc::clone(&compiled.id),
            matched_text: matched_text.into(),
            terminating_char,
            cursor_offset,
            generation: self.input_generation,
            trigger_config: Arc::clone(&compiled.trigger),
            replacement_text,
            command: compiled.command.clone(),
            propagate_case: expansion.propagate_case,
            form_template,
            form,
        })
    }

    pub(super) fn match_allowed(&self, config_index: usize, length: usize) -> bool {
        let expansion = &self.config.expansion[config_index];
        if self.terminal_apps_only && !self.focused_app_is_terminal() {
            return false;
        }
        if !self.app_filter_allows(config_index, expansion) {
            return false;
        }
        if expansion.match_mode != MatchMode::WordBoundary {
            return true;
        }
        match self.buffer.iter().rev().nth(length) {
            Some(character) if is_word_character(*character) => false,
            Some(character) if is_apostrophe(*character) => self
                .buffer
                .iter()
                .rev()
                .nth(length + 1)
                // Nothing before the apostrophe is a boundary only at a
                // known start of input; evicted text may have been a word.
                .map_or(!self.buffer_truncated, |before| !is_word_character(*before)),
            Some(_) => true,
            None => !self.buffer_truncated,
        }
    }

    /// Whether the focused window is in the daemon's automatic capture
    /// allowlist. This includes `settings.terminal_apps` and, when enabled,
    /// `settings.raw_capture_apps`. Fails closed without a known window or app ID.
    pub fn focused_app_is_terminal(&self) -> bool {
        let Some(app_id) = self
            .normalized_window
            .as_ref()
            .and_then(|window| window.app_id.as_deref())
        else {
            return false;
        };
        self.terminal_app_scope
            .iter()
            .any(|(filter, glob)| super::app_id_matches_scope(app_id, filter, glob.as_ref()))
    }

    /// Whether the focused window is one of `settings.terminal_apps` (not
    /// `raw_capture_apps`). Fails closed without a known app ID.
    pub fn focused_app_is_listed_terminal(&self) -> bool {
        let Some(app_id) = self
            .normalized_window
            .as_ref()
            .and_then(|window| window.app_id.as_deref())
        else {
            return false;
        };
        self.terminal_app_scope[..self.terminal_apps_len]
            .iter()
            .any(|(filter, glob)| super::app_id_matches_scope(app_id, filter, glob.as_ref()))
    }

    /// An empty app filter matches everywhere. Each configured filter names
    /// its source explicitly; app IDs never fall back to editable titles.
    pub(super) fn app_filter_allows(
        &self,
        config_index: usize,
        expansion: &ExpansionConfig,
    ) -> bool {
        if expansion.app_filter.is_empty() {
            return true;
        }
        let Some(window) = &self.normalized_window else {
            return false;
        };
        self.validated.app_filters[config_index]
            .iter()
            .enumerate()
            .any(|(filter_index, filter)| match filter {
                AppFilter::AppIdExact(_)
                | AppFilter::AppIdGlob(_)
                | AppFilter::ProcessExecutableExact(_)
                | AppFilter::ProcessNameExact(_) => {
                    window.app_id.as_deref().is_some_and(|app_id| {
                        super::app_id_matches_scope(
                            app_id,
                            filter,
                            self.app_filter_globs[config_index][filter_index].as_ref(),
                        )
                    })
                }
                AppFilter::TitleContains(title_filter) => {
                    if self.runtime_policy.disable_title_matching {
                        false
                    } else {
                        window
                            .title
                            .as_deref()
                            .is_some_and(|title| title.contains(title_filter))
                    }
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{app_id_globs_overlap, glob_matches};

    #[test]
    fn question_mark_matches_one_unicode_scalar() {
        for character in ["é", "ö", "你", "Ж"] {
            assert!(glob_matches("?", character));
            assert!(glob_matches("x?x", &format!("x{character}x")));
        }
    }

    #[test]
    fn app_id_glob_overlap_uses_matcher_wildcard_and_reserved_scope_semantics() {
        assert!(app_id_globs_overlap("org.example.*", "org.example.?ditor"));
        assert!(!app_id_globs_overlap("org.example.*", "org.other.*"));
        assert!(!app_id_globs_overlap(
            "process-executable:*",
            "process-executable:/usr/bin/*"
        ));
    }

    #[test]
    fn question_mark_does_not_match_multiple_unicode_scalars() {
        assert!(!glob_matches("?", "éé"));
        assert!(!glob_matches("?", "你Ж"));
        assert!(!glob_matches("x?x", "xééx"));
    }

    #[test]
    fn star_keeps_matching_across_unicode_scalars() {
        assert!(glob_matches("*你*", "prefix你suffix"));
        assert!(glob_matches("你*Ж", "你éöЖ"));
        assert!(!glob_matches("你*Ж", "你éöж"));
    }

    #[test]
    fn star_matches_the_empty_string() {
        assert!(glob_matches("*foo", "foo"));
        assert!(glob_matches("a*b", "ab"));
        assert!(glob_matches("org.*", "org."));
        assert!(glob_matches("firefox*", "firefox"));
        assert!(glob_matches("*", ""));
        assert!(glob_matches("a**b", "ab"));
        assert!(glob_matches("org.*.app", "org.kde.app"));
        assert!(!glob_matches("a*b", "a"));
        assert!(!glob_matches("*foo", "fo"));
    }

    #[test]
    fn adversarial_wildcards_terminate_without_matching() {
        let pattern = "*a*a*a*a*a*a*a*z";
        let value = "a".repeat(2_000);
        assert!(!glob_matches(pattern, &value));
    }
}
