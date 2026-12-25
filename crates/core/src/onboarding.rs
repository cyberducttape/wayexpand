//! Whether a first-run or setup test can type a trigger and see exactly its
//! own snippet expand.
//!
//! The check runs the real [`ExpansionEngine`] rather than a copy of its
//! matching rules, so longest-match selection, continuation, word
//! boundaries, NFC normalization, regex triggers, aliases, case variants,
//! disabled groups and application filters always agree with what the daemon
//! does. The engine is built from a sanitized copy of the configuration:
//! every replacement is the snippet's own index, and commands, formatted
//! text, output files and templates are removed, so nothing is rendered, run,
//! read from the clipboard or typed.
//!
//! The test may be typed into any application, so the trigger must work in
//! every focus context, not only one. It is typed with no known window
//! (only global snippets apply) and in one window per application filter
//! that could affect it, chosen so that filter's snippets apply and, as far
//! as possible, no other filtered snippet does. That covers the worst cases:
//! allowing more filtered snippets at once only adds triggers that make a
//! shorter one wait, or competitors already seen on their own. A filter for
//! which no such window can be built (a glob with character classes, say)
//! makes the trigger [`OnboardingTriggerResult::Unavailable`] rather than
//! guessed at.

use crate::{AppFilter, Config, ExpansionEngine, InputEvent, WindowContext};

/// What [`OnboardingMatcher::verify`] found when typing one trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnboardingTriggerResult {
    /// The trigger's own snippet expands on its last character, alone, in
    /// every focus context.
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
    /// No active, typed, global snippet answers to this trigger (disabled, in
    /// a disabled group, word-boundary, limited to some applications, or
    /// absent); the configuration does not load; or an application filter
    /// that could affect it cannot be checked.
    Unavailable,
}

/// What the engine did with traced text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MatchTrace {
    /// The character position and snippet index of each expansion, in order.
    pub(crate) fired: Vec<(usize, Option<usize>)>,
    /// The snippet still waiting when the text ended, if any.
    pub(crate) pending: Option<usize>,
}

/// What verification needs to know about one snippet, without keeping a
/// second copy of the library.
struct SnippetFacts {
    /// Active, literal and global: a candidate the test may type.
    typeable: bool,
    regex: bool,
    /// Effective triggers (aliases and case variants) of an active literal
    /// snippet; empty otherwise.
    triggers: Vec<String>,
    /// First characters of the effective triggers, or `None` for a regex,
    /// which may match anything.
    first_chars: Option<Vec<char>>,
}

/// One engine over a configuration, reused for several triggers.
pub struct OnboardingMatcher {
    engine: ExpansionEngine,
    snippets: Vec<SnippetFacts>,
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
        }
        let snippets: Vec<SnippetFacts> = config
            .expansion
            .iter()
            .map(|expansion| {
                let active = config.expansion_is_active(expansion);
                let regex = expansion.is_regex();
                let triggers = if active && !regex {
                    expansion.effective_triggers()
                } else {
                    Vec::new()
                };
                SnippetFacts {
                    typeable: active && !regex && expansion.app_filter.is_empty(),
                    regex: active && regex,
                    first_chars: (!regex)
                        .then(|| triggers.iter().filter_map(|t| t.chars().next()).collect()),
                    triggers,
                }
            })
            .collect();
        let mut triggers: Vec<String> = snippets
            .iter()
            .flat_map(|snippet| snippet.triggers.iter().cloned())
            .collect();
        triggers.sort_unstable();
        let engine = ExpansionEngine::new(sanitized).ok()?;
        Some(Self {
            engine,
            snippets,
            triggers,
        })
    }

    /// Type `trigger` into an empty field in every focus context that could
    /// change the outcome, and report the first problem found.
    pub fn verify(&mut self, trigger: &str) -> OnboardingTriggerResult {
        let owner = self.snippets.iter().position(|snippet| {
            snippet.typeable && snippet.triggers.iter().any(|known| known == trigger)
        });
        let Some(owner) = owner else {
            return OnboardingTriggerResult::Unavailable;
        };
        let Some(contexts) = self.contexts_for(trigger) else {
            return OnboardingTriggerResult::Unavailable;
        };
        for window in contexts {
            self.engine.set_current_window(window);
            let result = self.verify_here(trigger, owner);
            if result != OnboardingTriggerResult::Ready {
                self.engine.set_current_window(None);
                return result;
            }
        }
        self.engine.set_current_window(None);
        OnboardingTriggerResult::Ready
    }

    /// Whether a new global snippet with `trigger` could be added and pass
    /// [`OnboardingMatcher::verify`]: no active trigger is or starts with it,
    /// and typing it expands nothing in any focus context. Conservative: a
    /// shorter trigger that would wait for the new one once it exists still
    /// counts against it, so a rejected trigger may still be usable; check
    /// with the snippet added before giving up.
    pub fn can_add(&mut self, trigger: &str) -> bool {
        if trigger.is_empty() || self.extended_or_equal(trigger) {
            return false;
        }
        let Some(contexts) = self.contexts_for(trigger) else {
            return false;
        };
        let mut clean = true;
        for window in contexts {
            self.engine.set_current_window(window);
            if !self.type_trigger(trigger).is_empty() {
                clean = false;
                break;
            }
        }
        self.engine.set_current_window(None);
        clean
    }

    /// Type `typed` into an empty field focused on `window`, as the daemon
    /// would match it, and report what fired. Diagnostics use this to report
    /// what really happens rather than reapplying the matching rules. `None`
    /// when `deadline` passes first.
    pub(crate) fn trace(
        &mut self,
        typed: &str,
        window: Option<WindowContext>,
        title_matching_disabled: bool,
        deadline: Option<std::time::Instant>,
    ) -> Option<MatchTrace> {
        self.engine
            .set_title_matching_disabled(title_matching_disabled);
        self.engine.set_current_window(window);
        self.engine.process(InputEvent::Reset);
        let mut fired = Vec::new();
        let mut finished = true;
        for (position, character) in typed.chars().enumerate() {
            if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
                finished = false;
                break;
            }
            for result in self.engine.process(InputEvent::TextChar(character)) {
                fired.push((position, result.replacement_text().parse().ok()));
            }
        }
        // What is still waiting (for a boundary or a continuation) is what
        // the end of input would complete.
        let pending = if finished {
            self.engine
                .process(InputEvent::EndOfInput)
                .first()
                .and_then(|result| result.replacement_text().parse().ok())
        } else {
            None
        };
        self.engine.process(InputEvent::Reset);
        self.engine.set_current_window(None);
        finished.then_some(MatchTrace { fired, pending })
    }

    fn verify_here(&mut self, trigger: &str, owner: usize) -> OnboardingTriggerResult {
        let fired = self.type_trigger(trigger);
        let last = trigger.chars().count().saturating_sub(1);
        if let Some(&(_, index)) = fired.iter().find(|(position, _)| *position < last) {
            return if index.is_some_and(|index| self.snippets[index].regex) {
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

    /// No known window, then one window per application filter of an active
    /// snippet that could affect typing `trigger`. `None` when such a filter
    /// has no window this can build and confirm.
    fn contexts_for(&mut self, trigger: &str) -> Option<Vec<Option<WindowContext>>> {
        let validated = std::sync::Arc::clone(self.engine.validated_config());
        let title_matching = !self.engine.title_matching_disabled();
        let mut needed: Vec<(usize, WindowContext)> = Vec::new();
        for (index, snippet) in self.snippets.iter().enumerate() {
            let filters = &validated.app_filters[index];
            let can_match = snippet.regex || !snippet.triggers.is_empty();
            if filters.is_empty() || !can_match {
                continue;
            }
            // A trigger can only take part while typing `trigger` if typing
            // passes through it: its first character appears in `trigger`.
            let relevant = snippet
                .first_chars
                .as_ref()
                .is_none_or(|first| first.iter().any(|character| trigger.contains(*character)));
            if !relevant {
                continue;
            }
            for filter in filters {
                // With title matching off, a title filter never applies.
                if matches!(filter, AppFilter::TitleContains(_)) && !title_matching {
                    continue;
                }
                needed.push((index, window_for(filter)));
            }
        }
        let mut contexts: Vec<Option<WindowContext>> = vec![None];
        for (index, window) in needed {
            // The window must really allow the snippet it was built for.
            self.engine.set_current_window(Some(window.clone()));
            let allowed = self.engine.snippet_allowed_in_current_window(index);
            self.engine.set_current_window(None);
            if !allowed {
                return None;
            }
            if !contexts.contains(&Some(window.clone())) {
                contexts.push(Some(window));
            }
        }
        Some(contexts)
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

/// A window that `filter` allows, under an application ID no ordinary
/// filter names, so other filtered snippets apply as little as possible.
fn window_for(filter: &AppFilter) -> WindowContext {
    const NEUTRAL_APP_ID: &str = "wayexpand.onboarding.check";
    let (app_id, title) = match filter {
        AppFilter::AppIdExact(app_id) => (app_id.clone(), None),
        // Simplest text the glob could match; confirmed by the engine.
        AppFilter::AppIdGlob(pattern) => (pattern.replace('*', "").replace('?', "a"), None),
        AppFilter::ProcessExecutableExact(path) => (
            format!("{}{path}", crate::PROCESS_EXECUTABLE_APP_ID_PREFIX),
            None,
        ),
        AppFilter::ProcessNameExact(name) => {
            (format!("{}{name}", crate::PROCESS_NAME_APP_ID_PREFIX), None)
        }
        AppFilter::TitleContains(text) => (NEUTRAL_APP_ID.to_owned(), Some(text.clone())),
    };
    WindowContext {
        app_id: Some(app_id),
        title,
        instance_id: Some(NEUTRAL_APP_ID.to_owned()),
    }
}
