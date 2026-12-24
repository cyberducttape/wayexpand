//! Whether a first-run or setup test can type a trigger and see exactly its
//! own snippet expand.
//!
//! The check runs the real [`ExpansionEngine`] rather than a copy of its
//! matching rules, so longest-match selection, continuation, word
//! boundaries, NFC normalization, regex triggers, aliases, case variants
//! and disabled groups always agree with what the daemon does. The engine is
//! built from a sanitized copy of the configuration: every replacement is
//! the snippet's own index, and commands, formatted text, output files and
//! templates are removed, so nothing is rendered, run, read from the
//! clipboard or typed. Application filters are removed as well: the test may
//! be typed into any application, so a snippet limited to one still counts.

use crate::{Config, ExpansionConfig, ExpansionEngine, InputEvent};

/// What [`OnboardingMatcher::verify`] found when typing one trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingTriggerResult {
    /// The trigger's own snippet expands on its last character, alone.
    Ready,
    /// A longer trigger extends it, so the engine waits instead of expanding.
    RequiresContinuation,
    /// Another literal trigger expands before the trigger is complete.
    EarlierLiteralMatch,
    /// A regex trigger expands before the trigger is complete.
    EarlierRegexMatch,
    /// Something other than the trigger's own snippet expands on its last
    /// character.
    WrongExpansion,
    /// No active, typed snippet answers to this trigger (disabled, in a
    /// disabled group, word-boundary, or absent), or the configuration does
    /// not load.
    Unavailable,
}

/// One engine over a configuration, reused for several triggers.
pub struct OnboardingMatcher {
    engine: ExpansionEngine,
    config: Config,
    /// Every active literal effective trigger, sorted, for prefix queries.
    triggers: Vec<String>,
}

impl OnboardingMatcher {
    /// `None` when the configuration does not validate, in which case the
    /// daemon could not load it either.
    pub fn new(config: &Config) -> Option<Self> {
        let mut sanitized = config.clone();
        for (index, expansion) in sanitized.expansion.iter_mut().enumerate() {
            expansion.replacement = index.to_string();
            expansion.html = None;
            expansion.command = None;
            expansion.output_file = None;
            expansion.app_filter.clear();
        }
        let mut triggers: Vec<String> = config
            .expansion
            .iter()
            .filter(|expansion| config.expansion_is_active(expansion) && !expansion.is_regex())
            .flat_map(ExpansionConfig::effective_triggers)
            .collect();
        triggers.sort_unstable();
        let engine = ExpansionEngine::new(sanitized).ok()?;
        Some(Self {
            engine,
            config: config.clone(),
            triggers,
        })
    }

    /// Type `trigger` into an empty field and report what expands.
    pub fn verify(&mut self, trigger: &str) -> OnboardingTriggerResult {
        let owner = self.config.expansion.iter().position(|expansion| {
            self.config.expansion_is_active(expansion)
                && !expansion.is_regex()
                && expansion.answers_to(trigger)
        });
        let Some(owner) = owner else {
            return OnboardingTriggerResult::Unavailable;
        };
        let fired = self.type_trigger(trigger);
        let last = trigger.chars().count().saturating_sub(1);
        if let Some(&(_, index)) = fired.iter().find(|(position, _)| *position < last) {
            return if index.is_some_and(|index| self.config.expansion[index].is_regex()) {
                OnboardingTriggerResult::EarlierRegexMatch
            } else {
                OnboardingTriggerResult::EarlierLiteralMatch
            };
        }
        match fired.as_slice() {
            [(_, Some(index))] if *index == owner => OnboardingTriggerResult::Ready,
            [_, ..] => OnboardingTriggerResult::WrongExpansion,
            [] if self.extended(trigger) => OnboardingTriggerResult::RequiresContinuation,
            [] => OnboardingTriggerResult::Unavailable,
        }
    }

    /// Whether a new snippet with `trigger` could be added and pass
    /// [`OnboardingMatcher::verify`]: no active trigger is or starts with it,
    /// and typing it expands nothing. Conservative: a shorter trigger that
    /// would wait for the new one once it exists still counts against it.
    pub fn can_add(&mut self, trigger: &str) -> bool {
        !trigger.is_empty()
            && !self.extended_or_equal(trigger)
            && self.type_trigger(trigger).is_empty()
    }

    /// The character position and snippet index of each expansion while
    /// typing `trigger` from an empty buffer.
    fn type_trigger(&mut self, trigger: &str) -> Vec<(usize, Option<usize>)> {
        self.engine.process(InputEvent::Reset);
        let mut fired = Vec::new();
        for (position, character) in trigger.chars().enumerate() {
            for result in self.engine.process(InputEvent::TextChar(character)) {
                fired.push((position, result.replacement_text().parse().ok()));
            }
        }
        self.engine.process(InputEvent::Reset);
        fired
    }

    fn extended(&self, trigger: &str) -> bool {
        self.with_prefix(trigger)
            .any(|candidate| candidate.len() > trigger.len())
    }

    fn extended_or_equal(&self, trigger: &str) -> bool {
        self.with_prefix(trigger).next().is_some()
    }

    fn with_prefix<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = &'a String> + 'a {
        let start = self
            .triggers
            .partition_point(|candidate| candidate.as_str() < prefix);
        self.triggers[start..]
            .iter()
            .take_while(move |candidate| candidate.starts_with(prefix))
    }
}
