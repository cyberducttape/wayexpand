//! Regex triggers (`match_mode = "regex"`).
//!
//! A separate, bounded path beside the literal trie: patterns are compiled
//! once per validated generation, anchored to the end of the typing buffer,
//! and run as one combined [`regex::RegexSet`] pass only on keystrokes that
//! complete no literal trigger. The `regex` crate guarantees linear-time
//! matching (no backreferences or lookaround), so no pattern can stall input.

use crate::limits::{MAX_REGEX_PATTERN_BYTES, MAX_REGEX_PROGRAM_BYTES};
use crate::FormValues;
use regex::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};

/// Why a pattern was refused. Static text only: the pattern itself is
/// snippet content and must not reach user-facing summaries.
pub(crate) fn compile(pattern: &str) -> Result<Regex, &'static str> {
    if pattern.len() > MAX_REGEX_PATTERN_BYTES {
        return Err("pattern is longer than 512 bytes");
    }
    let build = |source: &str| {
        RegexBuilder::new(source)
            .size_limit(MAX_REGEX_PROGRAM_BYTES)
            .dfa_size_limit(MAX_REGEX_PROGRAM_BYTES)
            .build()
            .map_err(|error| match error {
                regex::Error::CompiledTooBig(_) => "pattern compiles to more than 256 KiB",
                _ => "pattern is not a valid regular expression",
            })
    };
    // The pattern must be valid on its own. Otherwise it can close the
    // anchoring group early: `x)|(y` becomes `(?:x)|(y)\z`, whose first
    // branch matches anywhere.
    build(pattern)?;
    let regex = build(&anchored(pattern))?;
    if regex.is_match("") {
        // It would match at every keystroke.
        return Err("pattern can match empty text");
    }
    Ok(regex)
}

/// Group names a template may use as `{{capture:NAME}}`.
pub(crate) fn capture_names(regex: &Regex) -> impl Iterator<Item = &str> {
    regex.capture_names().flatten()
}

fn anchored(pattern: &str) -> String {
    // `\z` is the true end of the buffer, unlike `$` under `(?m)`.
    format!(r"(?:{pattern})\z")
}

/// The regex triggers of one validated generation.
pub(crate) struct RegexTriggers {
    set: RegexSet,
    /// Config index and compiled pattern, in configuration order.
    entries: Vec<(usize, Regex)>,
}

/// A regex trigger that matched at the end of the buffer.
pub(crate) struct RegexMatch {
    pub(crate) config_index: usize,
    /// Byte offset where the match starts in the searched text.
    pub(crate) start: usize,
    /// Every named group, with an empty value for one that did not take part.
    pub(crate) captures: FormValues,
}

impl RegexTriggers {
    /// `entries` are already validated with [`compile`]. `Ok(None)` when
    /// there are none, so a configuration without regex triggers costs
    /// nothing; `Err` when the combined program is too large, which must
    /// refuse the configuration rather than silently drop every regex
    /// trigger.
    pub(crate) fn new(entries: Vec<(usize, Regex)>) -> Result<Option<Self>, regex::Error> {
        if entries.is_empty() {
            return Ok(None);
        }
        let set = RegexSetBuilder::new(entries.iter().map(|(_, regex)| regex.as_str()))
            .size_limit(MAX_REGEX_PROGRAM_BYTES.saturating_mul(entries.len()))
            .dfa_size_limit(MAX_REGEX_PROGRAM_BYTES.saturating_mul(entries.len()))
            .build()?;
        Ok(Some(Self { set, entries }))
    }

    /// The one trigger that matches a non-empty suffix of `text` and that
    /// `allowed(config_index, start)` accepts. Two or more such triggers are
    /// ambiguous and match nothing: configuration order is no tiebreak,
    /// since layered and merged libraries do not preserve it.
    pub(crate) fn find(
        &self,
        text: &str,
        mut allowed: impl FnMut(usize, usize) -> bool,
    ) -> Option<RegexMatch> {
        let mut found = None;
        for slot in self.set.matches(text).iter() {
            let (_, regex) = &self.entries[slot];
            let Some(whole) = regex.find(text) else {
                continue;
            };
            // Anchoring makes every match end at the buffer's end; check it
            // anyway, since deletion runs from the start to the end.
            if whole.is_empty()
                || whole.end() != text.len()
                || !allowed(self.entries[slot].0, whole.start())
            {
                continue;
            }
            if found.replace(slot).is_some() {
                return None;
            }
        }
        let (config_index, regex) = &self.entries[found?];
        let captures = regex.captures(text)?;
        let captures_values = regex
            .capture_names()
            .enumerate()
            .filter_map(|(group, name)| {
                let name = name?;
                let value = captures.get(group).map_or("", |value| value.as_str());
                Some((name.to_owned(), value.to_owned()))
            })
            .collect();
        Some(RegexMatch {
            config_index: *config_index,
            start: captures.get(0)?.start(),
            captures: captures_values,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triggers(patterns: &[&str]) -> RegexTriggers {
        RegexTriggers::new(
            patterns
                .iter()
                .enumerate()
                .map(|(index, pattern)| (index, compile(pattern).unwrap()))
                .collect(),
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn a_pattern_cannot_close_the_anchoring_group() {
        for pattern in [r"x)|(y", r"a)(?:b", r"x)|(?:"] {
            assert_eq!(
                compile(pattern).err(),
                Some("pattern is not a valid regular expression"),
                "{pattern}"
            );
        }
        // Ordinary alternation stays anchored as a whole.
        let set = triggers(&[r"foo|bar"]);
        assert!(set.find("foo x", |_, _| true).is_none());
        assert_eq!(set.find("x bar", |_, _| true).unwrap().start, 2);
    }

    #[test]
    fn matches_only_at_the_end_of_the_buffer() {
        let set = triggers(&[r":c(?P<n>\d+)="]);
        assert!(set.find("x :c12= y", |_, _| true).is_none());
        let found = set.find("x :c12=", |_, _| true).unwrap();
        assert_eq!(found.config_index, 0);
        assert_eq!(found.start, 2);
        assert_eq!(found.captures.get("n").map(String::as_str), Some("12"));
    }

    #[test]
    fn ambiguous_matches_match_nothing() {
        let set = triggers(&[r":a(?P<x>\w)", r":(?P<y>\w+)"]);
        assert!(set.find(":ab", |_, _| true).is_none());
        // A trigger that may not fire here (app filter) is no rival.
        assert_eq!(
            set.find(":ab", |index, _| index != 0).unwrap().config_index,
            1
        );
        assert_eq!(set.find(":cd", |_, _| true).unwrap().config_index, 1);
        assert!(set.find(":ab", |_, _| false).is_none());
    }

    #[test]
    fn groups_that_did_not_take_part_are_empty() {
        let set = triggers(&[r":t(?:(?P<a>a)|(?P<b>b))"]);
        let found = set.find(":tb", |_, _| true).unwrap();
        assert_eq!(found.captures.get("a").map(String::as_str), Some(""));
        assert_eq!(found.captures.get("b").map(String::as_str), Some("b"));
    }

    #[test]
    fn unusable_patterns_are_refused_without_echoing_them() {
        assert_eq!(compile("a*").unwrap_err(), "pattern can match empty text");
        assert_eq!(
            compile("(?m)^").unwrap_err(),
            "pattern can match empty text"
        );
        assert_eq!(
            compile("secret(").unwrap_err(),
            "pattern is not a valid regular expression"
        );
        // Backreferences and lookaround need backtracking; the regex crate
        // refuses them rather than risk exponential time.
        assert!(compile(r"(a)\1").is_err());
        assert!(compile(r"(?=a)a").is_err());
        assert_eq!(
            compile(&"a".repeat(MAX_REGEX_PATTERN_BYTES + 1)).unwrap_err(),
            "pattern is longer than 512 bytes"
        );
        assert_eq!(
            compile(r"\w{1000}\w{1000}").unwrap_err(),
            "pattern compiles to more than 256 KiB"
        );
    }
}
