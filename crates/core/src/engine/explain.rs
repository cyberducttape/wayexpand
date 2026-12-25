//! Side-effect-free explanation of whether typed text would expand, and if
//! not, which check stops it. Runs the same decisions the matcher and
//! dispatcher make, against the engine's current state, without executing
//! commands or changing matcher state. Replacement text is never included,
//! only its size.

use serde::Serialize;
use std::time::{Duration, Instant};

use super::{route_limit, ExpansionEngine, RouteLimit};
use crate::{AppFilter, InjectorCapabilities, MatchMode, ReplacementGuarantee};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    Warn,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExplainCheck {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Explanation {
    pub typed: String,
    /// The configured trigger of the snippet the text resolves to, if any.
    pub snippet: Option<String>,
    pub checks: Vec<ExplainCheck>,
    /// The trigger is recognized but has not expanded yet: it waits for a
    /// space or punctuation, or for the next key in case a longer trigger
    /// follows. Not a failure, but not an expansion either.
    #[serde(default)]
    pub pending: bool,
}

impl Explanation {
    pub fn push(&mut self, name: &'static str, status: CheckStatus, detail: impl Into<String>) {
        self.checks.push(ExplainCheck {
            name,
            status,
            detail: detail.into(),
        });
    }

    /// The first failing check, or `None` when the text would expand.
    pub fn suppressed_by(&self) -> Option<&ExplainCheck> {
        self.checks
            .iter()
            .find(|check| check.status == CheckStatus::Fail)
    }

    /// Whether typing the text expands it, now: no check fails and the
    /// trigger is not still waiting to be completed.
    pub fn would_expand(&self) -> bool {
        self.suppressed_by().is_none() && !self.pending
    }

    /// A checklist for terminals: one line per check and a result line.
    pub fn render_text(&self) -> String {
        let mut text = format!("Typed: {}\n\n", self.typed);
        for check in &self.checks {
            let mark = match check.status {
                CheckStatus::Pass => "✓",
                CheckStatus::Fail => "✗",
                CheckStatus::Warn => "!",
                CheckStatus::Info => "·",
            };
            text.push_str(&format!("{mark} {}: {}\n", check.name, check.detail));
        }
        text.push('\n');
        match self.suppressed_by() {
            Some(check) => text.push_str(&format!("Result: suppressed by {}.\n", check.name)),
            None if self.pending => {
                text.push_str("Result: not yet expanded; the trigger is waiting to be completed.\n")
            }
            None => text.push_str("Result: would expand.\n"),
        }
        text
    }
}

const ENGINE_UNAVAILABLE: &str =
    "the matching engine could not be built for this configuration, so whether the text expands \
     is not known; the other checks are an approximation";

/// What a trace says happened to the explained text.
struct TraceVerdict {
    /// The snippet that expanded as the result, followed by nothing but
    /// spaces or punctuation.
    fired: Option<usize>,
    followed_by_text: bool,
    /// An expansion that came first and cut the text short.
    interruption: Option<String>,
    /// The snippet still waiting at the end of the text.
    pending: Option<usize>,
    /// How many characters of the text the engine had seen when the result
    /// expanded (the whole text while pending).
    matched_chars: usize,
}

impl ExpansionEngine {
    const DIAGNOSTIC_BUDGET: Duration = Duration::from_millis(100);
    /// Explain what would happen if `typed` were typed now. `backend` is the
    /// policy identity of the active output route (for example `libei` or
    /// `ibus`), used for the organization backend allowlist.
    pub fn explain(&self, typed: &str, backend: &str) -> Explanation {
        self.explain_impl(typed, backend, true, None)
    }

    /// Explain a control-socket request without rendering the replacement.
    /// Dynamic template variables can access clipboard/environment state and
    /// may block, so diagnostics must describe their presence without
    /// resolving them.
    pub fn explain_diagnostic(&self, typed: &str, backend: &str) -> Explanation {
        self.explain_impl(
            typed,
            backend,
            false,
            Some(Instant::now() + Self::DIAGNOSTIC_BUDGET),
        )
    }

    fn explain_impl(
        &self,
        typed: &str,
        backend: &str,
        render_replacement: bool,
        deadline: Option<Instant>,
    ) -> Explanation {
        // What the engine really does with this text, typed into an empty
        // field in the focused window, over a sanitized configuration (no
        // commands, templates, clipboard or output). The text is traced as
        // given: trailing whitespace or punctuation can complete a
        // word-boundary trigger, or simply follow an immediate one.
        let raw = typed;
        let typed = raw.trim_end().to_owned();
        let trace = match self.diagnostic_trace(raw, deadline) {
            Ok(trace) => trace,
            Err(()) => return diagnostic_budget_exceeded(&typed),
        };
        let verdict = trace.as_ref().map(|trace| self.trace_verdict(trace, raw));
        let (fired, interruption, pending) = match &verdict {
            Some(verdict) => (verdict.fired, verdict.interruption.clone(), verdict.pending),
            None => (None, None, None),
        };
        let mut explanation = Explanation {
            typed: typed.clone(),
            snippet: None,
            checks: Vec::new(),
            pending: false,
        };

        // The snippet whose trigger, alias, or variant the text ends with;
        // the longest such trigger wins, as it would for the matcher.
        let engine_choice = fired.or(pending);
        let matched_text = verdict.as_ref().map_or(raw, |verdict| {
            raw.char_indices()
                .nth(verdict.matched_chars)
                .map_or(raw, |(end, _)| &raw[..end])
        });
        let mut candidate: Option<(usize, String)> =
            engine_choice.map(|index| (index, self.fired_variant(index, matched_text)));
        for (index, expansion) in self.config.expansion.iter().enumerate() {
            if engine_choice.is_some() {
                break;
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return diagnostic_budget_exceeded(&typed);
            }
            // A regex trigger's source is a pattern, not text to compare;
            // one that matches is found by the trace above.
            if expansion.is_regex() {
                continue;
            }
            for variant in expansion.effective_triggers() {
                if !typed.ends_with(&variant) {
                    continue;
                }
                // As the matcher does, an active trigger the focused window
                // allows wins over a longer one in a disabled group or one
                // it does not allow.
                let key = (
                    self.config.expansion_is_active(expansion),
                    expansion.is_keyboard_matchable(),
                    self.app_filter_allows(index, expansion),
                    expansion.enabled,
                    variant.chars().count(),
                );
                let replaces = candidate.as_ref().is_none_or(|(previous_index, previous)| {
                    let previous_expansion = &self.config.expansion[*previous_index];
                    key >= (
                        self.config.expansion_is_active(previous_expansion),
                        previous_expansion.is_keyboard_matchable(),
                        self.app_filter_allows(*previous_index, previous_expansion),
                        previous_expansion.enabled,
                        previous.chars().count(),
                    )
                });
                if replaces {
                    candidate = Some((index, variant));
                }
            }
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return diagnostic_budget_exceeded(&typed);
        }
        let Some((index, variant)) = candidate else {
            let hint = if deadline.is_some() {
                match self.no_match_hint_until(&typed, deadline) {
                    Some(hint) => hint,
                    None => return diagnostic_budget_exceeded(&typed),
                }
            } else {
                self.no_match_hint(&typed)
            };
            explanation.push("trigger", CheckStatus::Fail, hint);
            if let Some(interruption) = interruption {
                explanation.push("interrupted", CheckStatus::Fail, interruption);
            }
            if trace.is_none() {
                explanation.push("engine check", CheckStatus::Fail, ENGINE_UNAVAILABLE);
            }
            return explanation;
        };
        let expansion = &self.config.expansion[index];
        explanation.snippet = Some(expansion.trigger.clone());
        let how = if expansion.is_regex() {
            " (regex trigger)".to_owned()
        } else if variant == expansion.trigger {
            String::new()
        } else if expansion.aliases.contains(&variant) {
            format!(" (alias of {})", expansion.trigger)
        } else {
            format!(
                " (case or Unicode-normalization variant of {})",
                expansion.trigger
            )
        };
        explanation.push(
            "trigger",
            CheckStatus::Pass,
            format!("recognized as {variant}{how}"),
        );
        if let Some(interruption) = interruption {
            explanation.push("interrupted", CheckStatus::Fail, interruption);
        }
        match (&verdict, fired, pending) {
            (None, ..) => {
                explanation.push("engine check", CheckStatus::Fail, ENGINE_UNAVAILABLE);
            }
            (Some(verdict), Some(_), _) => {
                if verdict.followed_by_text {
                    explanation.push(
                        "result",
                        CheckStatus::Info,
                        "expands when its last character is typed; what follows is typed after \
                         the replacement",
                    );
                }
            }
            (Some(_), None, Some(_)) => {
                explanation.pending = true;
                explanation.push(
                "result",
                CheckStatus::Warn,
                if expansion.match_mode == MatchMode::WordBoundary {
                    "nothing has expanded yet: it is waiting for a space or punctuation"
                } else {
                    "nothing has expanded yet: a longer trigger could still follow, so it waits \
                     for the next key"
                },
                );
            }
            // The engine did not expand the text. If nothing below explains
            // why (the snippet is active and allowed here), say what the
            // engine refused.
            (Some(verdict), None, None)
                if verdict.interruption.is_none()
                    && self.config.expansion_is_active(expansion)
                    && self.app_filter_allows(index, expansion)
                    && expansion.delivery != crate::ExpansionDelivery::GenerateOnly =>
            {
                explanation.push(
                    "engine check",
                    CheckStatus::Fail,
                    self.rejection_reason(index, &variant, &typed),
                );
            }
            _ => {}
        }

        if expansion.enabled {
            explanation.push("enabled", CheckStatus::Pass, "snippet is enabled");
        } else {
            explanation.push("enabled", CheckStatus::Fail, "snippet is disabled");
        }

        if !expansion.group.is_empty() {
            if self.config.group_enabled(&expansion.group) {
                explanation.push(
                    "group",
                    CheckStatus::Pass,
                    format!("group {} is on", expansion.group),
                );
            } else {
                explanation.push(
                    "group",
                    CheckStatus::Fail,
                    format!(
                        "group {group} is switched off (wayexpand group enable {group})",
                        group = expansion.group
                    ),
                );
            }
        }

        if expansion.delivery == crate::ExpansionDelivery::GenerateOnly {
            explanation.push(
                "delivery",
                CheckStatus::Fail,
                format!(
                    "generate-only template; render it with `wayexpand new {}`",
                    expansion.trigger
                ),
            );
            return explanation;
        }

        match expansion.match_mode {
            MatchMode::Immediate => {
                let longer = self
                    .config
                    .expansion
                    .iter()
                    .enumerate()
                    .take_while(|_| deadline.is_none_or(|deadline| Instant::now() < deadline))
                    // Only what the runtime matcher would wait for: active
                    // snippets the focused window allows.
                    .filter(|(other_index, other)| {
                        !other.is_regex()
                            && self.config.expansion_is_active(other)
                            && self.app_filter_allows(*other_index, other)
                    })
                    .find_map(|(_, other)| {
                        other.effective_triggers().into_iter().find(|trigger| {
                            trigger.len() > variant.len() && trigger.starts_with(variant.as_str())
                        })
                    });
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    return diagnostic_budget_exceeded(&typed);
                }
                match longer {
                    Some(longer) => explanation.push(
                        "match mode",
                        CheckStatus::Warn,
                        format!(
                            "immediate, but waits for the next key because {longer} starts with {variant}; Enter or Tab as that key leaves it unexpanded"
                        ),
                    ),
                    None => explanation.push(
                        "match mode",
                        CheckStatus::Info,
                        "immediate: fires as soon as the last character is typed",
                    ),
                }
            }
            MatchMode::WordBoundary => explanation.push(
                "match mode",
                CheckStatus::Info,
                "word boundary: fires when a space or punctuation follows, and the character \
                 before the trigger must not be a letter or digit. Enter and Tab do not \
                 complete it: the application has already acted on them",
            ),
            // Selected only when the trace saw the regex fire.
            MatchMode::Regex => explanation.push(
                "match mode",
                CheckStatus::Info,
                "regex: fires as soon as the pattern matches the end of what was typed",
            ),
        }

        self.explain_app_filter(&mut explanation, index);

        if self.user_paused {
            explanation.push("paused", CheckStatus::Fail, "WayExpand is paused");
        } else {
            explanation.push("paused", CheckStatus::Pass, "not paused");
        }
        if self.sensitive_focus {
            explanation.push(
                "sensitive field",
                CheckStatus::Fail,
                "the focused field is a password or sensitive field, or has not reported \
                 that it is safe",
            );
        } else {
            explanation.push(
                "sensitive field",
                CheckStatus::Info,
                "no sensitive-field signal is currently active; whether this field is safe is not \
                 verified by this check",
            );
        }
        if self.form_active {
            explanation.push(
                "form",
                CheckStatus::Fail,
                "another snippet form is open; capture resumes when it closes",
            );
        }
        if self.composition_active {
            explanation.push(
                "composition",
                CheckStatus::Fail,
                "an input-method composition (preedit) is active",
            );
        } else {
            explanation.push("composition", CheckStatus::Pass, "no active composition");
        }

        match &expansion.command {
            Some(command) => {
                if self.command_execution_disabled(command) {
                    explanation.push(
                        "command",
                        CheckStatus::Fail,
                        "command-backed, and command execution is disabled here (organization \
                         policy, direct programs on this route, or unavailable workers)",
                    );
                } else if let Some(action) = &command.action {
                    explanation.push(
                        "command",
                        CheckStatus::Info,
                        format!(
                            "runs Action Broker action {action}; the broker must be running and \
                             finish within {} ms",
                            command.timeout_ms
                        ),
                    );
                } else {
                    explanation.push(
                        "command",
                        CheckStatus::Info,
                        format!(
                            "runs {} and must finish within {} ms",
                            command.program, command.timeout_ms
                        ),
                    );
                }
            }
            None => {
                let variables = &self.validated.template_variables[index];
                if variables.iter().any(|name| name == "clipboard") {
                    explanation.push(
                        "variables",
                        CheckStatus::Info,
                        "reads the clipboard (allowed by settings.allow_clipboard)",
                    );
                }
                let env: Vec<&str> = variables
                    .iter()
                    .filter_map(|name| name.strip_prefix("env:"))
                    .map(str::trim)
                    .collect();
                if !env.is_empty() {
                    explanation.push(
                        "variables",
                        CheckStatus::Info,
                        format!("reads environment variables {}", env.join(", ")),
                    );
                }
                if variables.iter().any(|name| name.starts_with("snippet:")) {
                    explanation.push("variables", CheckStatus::Info, "includes other snippets");
                }
                if let Some(fields) = self
                    .validated
                    .form_fields
                    .get(index)
                    .and_then(Option::as_ref)
                {
                    let labels: Vec<&str> =
                        fields.iter().map(|field| field.label.as_str()).collect();
                    let exact_target_identity = self
                        .normalized_window
                        .as_ref()
                        .and_then(|window| window.instance_id.as_ref())
                        .is_some_and(|identity| {
                            !identity.is_empty()
                                && identity.len() <= super::MAX_WINDOW_INSTANCE_ID_BYTES
                        });
                    explanation.push(
                        "replacement",
                        CheckStatus::Info,
                        format!("opens a form for {} before typing", labels.join(", ")),
                    );
                    let guarantee = self.form_replacement_guarantee();
                    let route_verifiable = self.form_target_verifiable();
                    explanation.push(
                        "replacement assurance",
                        if route_verifiable {
                            CheckStatus::Pass
                        } else {
                            CheckStatus::Fail
                        },
                        match (guarantee, route_verifiable) {
                            (_, true) => "the active route verifies the trigger at the cursor before opening the form",
                            (ReplacementGuarantee::Unsupported, false) => "no connected route is known to verify the trigger at the cursor; the form will not open",
                            (_, false) => "the active route cannot verify the trigger at the cursor; the form will not open",
                        },
                    );
                    explanation.push(
                        "target identity",
                        if exact_target_identity {
                            CheckStatus::Pass
                        } else {
                            CheckStatus::Fail
                        },
                        if exact_target_identity {
                            "form output is applied only if focus returns to the exact original input target"
                        } else {
                            "backend does not provide a bounded exact input-target identity; the form will not open"
                        },
                    );
                    return explanation_with_policy(self, explanation, expansion, backend);
                }
                if !render_replacement {
                    explanation.push(
                        "replacement",
                        CheckStatus::Info,
                        "not rendered by control-socket diagnostics",
                    );
                } else {
                    match self.render_replacement(index) {
                        Ok((rendered, _)) => explanation.push(
                            "replacement",
                            CheckStatus::Pass,
                            format!("renders to {} characters", rendered.chars().count()),
                        ),
                        Err(error) => explanation.push(
                            "replacement",
                            CheckStatus::Fail,
                            format!("template cannot be rendered: {error}"),
                        ),
                    }
                }
            }
        }

        explanation_with_policy(self, explanation, expansion, backend)
    }

    /// Trace `typed` with the cached sanitized engine for the current
    /// configuration. `Ok(None)` when that engine cannot be built; `Err`
    /// when the deadline passes.
    fn diagnostic_trace(
        &self,
        typed: &str,
        deadline: Option<Instant>,
    ) -> Result<Option<crate::onboarding::MatchTrace>, ()> {
        use super::DiagnosticCache;
        // The cache lock is never held while the sanitized matcher is built,
        // and is waited for only until the deadline, so a cold build or a
        // concurrent diagnosis cannot hold a request past its budget.
        let expired = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
        let lock = || -> Result<std::sync::MutexGuard<'_, DiagnosticCache>, ()> {
            loop {
                match self.diagnostic_matcher.try_lock() {
                    Ok(guard) => return Ok(guard),
                    Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                        return Ok(poisoned.into_inner())
                    }
                    Err(std::sync::TryLockError::WouldBlock) => {}
                }
                if expired() {
                    return Err(());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let ours = |validated: &std::sync::Arc<crate::ValidatedConfig>| {
            std::sync::Arc::ptr_eq(validated, &self.validated)
        };
        let mut cache = lock()?;
        match &*cache {
            DiagnosticCache::Ready(cached) if ours(&cached.validated) => {}
            DiagnosticCache::Failed(validated) if ours(validated) => return Ok(None),
            _ => {
                drop(cache);
                #[cfg(test)]
                self.diagnostic_builds
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let built = crate::OnboardingMatcher::new(&self.config);
                // Kept even if the budget ran out while building, so a
                // retry is fast.
                cache = lock()?;
                *cache = match built {
                    Some(matcher) => DiagnosticCache::Ready(Box::new(super::DiagnosticMatcher {
                        validated: std::sync::Arc::clone(&self.validated),
                        matcher,
                    })),
                    None => DiagnosticCache::Failed(std::sync::Arc::clone(&self.validated)),
                };
            }
        }
        let DiagnosticCache::Ready(cached) = &mut *cache else {
            return Ok(None);
        };
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(());
        }
        cached
            .matcher
            .trace(
                typed,
                self.current_window.clone(),
                self.runtime_policy.disable_title_matching,
                deadline,
            )
            .map(Some)
            .ok_or(())
    }

    /// Read a trace: an expansion counts as the result when only
    /// non-alphanumeric text (a space, punctuation) follows it; any earlier
    /// expansion, or one followed by more of a word, interrupted the text.
    fn trace_verdict(&self, trace: &crate::onboarding::MatchTrace, typed: &str) -> TraceVerdict {
        let known =
            |index: Option<usize>| index.filter(|index| *index < self.config.expansion.len());
        let characters: Vec<char> = typed.chars().collect();
        let result = trace.fired.last().filter(|(position, _)| {
            characters[position + 1..]
                .iter()
                .all(|character| !character.is_alphanumeric())
        });
        let interrupter = match result {
            Some(_) if trace.fired.len() == 1 => None,
            _ => trace.fired.first(),
        };
        let interruption = interrupter.map(|(position, index)| {
            let first = known(*index).map_or_else(
                || "another snippet".to_owned(),
                |index| self.config.expansion[index].trigger.clone(),
            );
            format!(
                "{first} expands first, after {} characters, so the rest is typed after its \
                 replacement",
                position + 1
            )
        });
        TraceVerdict {
            fired: result.and_then(|(_, index)| known(*index)),
            followed_by_text: result.is_some_and(|(position, _)| position + 1 < characters.len()),
            interruption,
            pending: known(trace.pending),
            matched_chars: result.map_or(characters.len(), |(position, _)| position + 1),
        }
    }

    /// Why the engine refused `variant` of snippet `index` at the end of
    /// `typed`, as far as can be told.
    fn rejection_reason(&self, index: usize, variant: &str, typed: &str) -> String {
        let expansion = &self.config.expansion[index];
        if let Some(start) = typed.len().checked_sub(variant.len()) {
            if typed.is_char_boundary(start) && typed[start..] == *variant {
                let before = typed[..start].chars().next_back();
                if expansion.match_mode == MatchMode::WordBoundary
                    && before.is_some_and(char::is_alphanumeric)
                {
                    return "the character before the trigger is a letter or digit, so this \
                            word-boundary trigger does not apply"
                        .to_owned();
                }
                let on_boundary = start == 0
                    || unicode_segmentation::GraphemeCursor::new(start, typed.len(), true)
                        .is_boundary(typed, 0)
                        .unwrap_or(false);
                if !on_boundary {
                    return "the trigger starts inside a larger character (a grapheme cluster \
                            such as an emoji sequence or an accented letter), so it is not \
                            replaced"
                        .to_owned();
                }
            }
        }
        "the matching engine does not expand this text here".to_owned()
    }

    /// The trigger, alias or variant of snippet `index` that `typed` ends
    /// with (before a word-boundary character, if one completed it), or the
    /// configured trigger (a regex's pattern) when none does. `typed` is the
    /// text up to where the engine expanded, so what was typed after the
    /// expansion cannot hide the alias that fired.
    fn fired_variant(&self, index: usize, typed: &str) -> String {
        let expansion = &self.config.expansion[index];
        if expansion.is_regex() {
            return expansion.trigger.clone();
        }
        let before_last = typed
            .char_indices()
            .next_back()
            .map_or("", |(start, _)| &typed[..start]);
        let variants = expansion.effective_triggers();
        [typed, before_last]
            .into_iter()
            .find_map(|text| {
                variants
                    .iter()
                    .filter(|variant| text.ends_with(variant.as_str()))
                    .max_by_key(|variant| variant.len())
                    .cloned()
            })
            .unwrap_or_else(|| expansion.trigger.clone())
    }

    fn explain_app_filter(&self, explanation: &mut Explanation, index: usize) {
        let expansion = &self.config.expansion[index];
        if expansion.app_filter.is_empty() {
            explanation.push(
                "app filter",
                CheckStatus::Pass,
                "applies in every application",
            );
            return;
        }
        let filters = expansion.app_filter.join(", ");
        let Some(window) = &self.normalized_window else {
            explanation.push(
                "app filter",
                CheckStatus::Fail,
                format!(
                    "limited to {filters}, but no focused application is known (window tracking \
                     is unavailable on this route); app-filtered snippets fail closed"
                ),
            );
            return;
        };
        let app = window.app_id.as_deref().unwrap_or("(unknown app ID)");
        let title_disabled = self.runtime_policy.disable_title_matching
            && self.validated.app_filters[index]
                .iter()
                .any(|filter| matches!(filter, AppFilter::TitleContains(_)));
        if self.app_filter_allows(index, expansion) {
            explanation.push(
                "app filter",
                CheckStatus::Pass,
                format!("active application {app} matches {filters}"),
            );
        } else {
            let mut detail = format!("active application {app} is not allowed by {filters}");
            if title_disabled {
                detail.push_str(" (title filters are disabled by organization policy)");
            }
            explanation.push("app filter", CheckStatus::Fail, detail);
        }
    }

    fn no_match_hint(&self, typed: &str) -> String {
        self.no_match_hint_until(typed, None)
            .unwrap_or_else(|| "diagnostic time budget exceeded; retry".to_owned())
    }

    fn no_match_hint_until(&self, typed: &str, deadline: Option<Instant>) -> Option<String> {
        let lowered = typed.to_lowercase();
        for expansion in self.config.expansion.iter().filter(|e| !e.is_regex()) {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return None;
            }
            for trigger in std::iter::once(&expansion.trigger).chain(&expansion.aliases) {
                if lowered.ends_with(&trigger.to_lowercase()) && !expansion.propagate_case {
                    return Some(format!(
                        "no snippet uses this trigger; {trigger} differs only in case (type it \
                         exactly, or enable case propagation on that snippet)"
                    ));
                }
            }
        }
        let mut prefix_of = None;
        for expansion in self.config.expansion.iter().filter(|e| !e.is_regex()) {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return None;
            }
            prefix_of = std::iter::once(&expansion.trigger)
                .chain(&expansion.aliases)
                .find(|trigger| trigger.starts_with(typed) && trigger.as_str() != typed);
            if prefix_of.is_some() {
                break;
            }
        }
        Some(match prefix_of {
            Some(trigger) => {
                format!("no snippet uses this trigger; it is only the start of {trigger}")
            }
            None => "no snippet uses this trigger".to_owned(),
        })
    }
}

fn diagnostic_budget_exceeded(typed: &str) -> Explanation {
    let mut explanation = Explanation {
        typed: typed.to_owned(),
        snippet: None,
        checks: Vec::new(),
        pending: false,
    };
    explanation.push(
        "diagnostics",
        CheckStatus::Fail,
        "time budget exceeded; retry",
    );
    explanation
}

/// Whether an output route can type a snippet as configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteFit {
    /// The route can type the replacement as rendered now.
    Types,
    /// Non-ASCII text on a layout-checked route: typed only when the active
    /// keyboard layout produces every character directly.
    DependsOnLayout,
    /// The route refuses the replacement before typing.
    Refused(RouteLimit),
    /// Command or form output, or a template that cannot be rendered ahead
    /// of time: the route checks the text when the snippet fires.
    CheckedWhenUsed,
}

/// Append the organization-policy check and return the explanation.
impl ExpansionEngine {
    /// Whether `capabilities` can type snippet `index` as configured: the
    /// same check the daemon makes before typing, applied to the replacement
    /// rendered now. `explain` and the GUI snippet list both use it.
    pub fn route_fit(&self, index: usize, capabilities: &InjectorCapabilities) -> RouteFit {
        let Some(expansion) = self.config.expansion.get(index) else {
            return RouteFit::CheckedWhenUsed;
        };
        if expansion.command.is_some()
            || self
                .validated
                .form_fields
                .get(index)
                .is_some_and(Option::is_some)
        {
            return RouteFit::CheckedWhenUsed;
        }
        let Ok((rendered, cursor_offset)) = self.render_replacement(index) else {
            return RouteFit::CheckedWhenUsed;
        };
        match route_limit(capabilities, &rendered, None, cursor_offset) {
            Some(limit) => RouteFit::Refused(limit),
            // Whether the active layout reaches every character is checked
            // when the expansion fires; it cannot be known ahead of time.
            None if !capabilities.full_unicode
                && capabilities.layout_checked_text
                && !rendered.is_ascii() =>
            {
                RouteFit::DependsOnLayout
            }
            None => RouteFit::Types,
        }
    }

    /// Add whether the output route can type the snippet `explanation`
    /// resolved to exactly as written: the same check the daemon makes
    /// before typing. Command and form snippets are skipped, since their
    /// text is not known until they run.
    pub fn explain_output_route(
        &self,
        explanation: &mut Explanation,
        capabilities: &InjectorCapabilities,
    ) {
        let Some(trigger) = explanation.snippet.as_deref() else {
            return;
        };
        let Some(index) = self
            .config
            .expansion
            .iter()
            .position(|expansion| expansion.answers_to(trigger))
        else {
            return;
        };
        let mode = capabilities.insertion_mode;
        match self.route_fit(index, capabilities) {
            RouteFit::CheckedWhenUsed => {}
            RouteFit::DependsOnLayout => explanation.push(
                "output route",
                CheckStatus::Info,
                format!(
                    "{mode} types non-ASCII characters only when the active keyboard \
                         layout produces them directly; a character it cannot type is \
                         refused before anything is erased"
                ),
            ),
            RouteFit::Types => explanation.push(
                "output route",
                CheckStatus::Pass,
                format!("{mode} can type the replacement"),
            ),
            RouteFit::Refused(RouteLimit::Unicode {
                character,
                position,
            }) => explanation.push(
                "output route",
                CheckStatus::Fail,
                format!(
                    "{mode} types only ASCII, and the replacement has {} at character \
                     {position}; {}",
                    describe_non_ascii(character),
                    if invisible_name(character).is_some() {
                        "it was probably pasted in by accident: replace it with a plain \
                         character"
                    } else {
                        "remove it, or use an output route with full Unicode support \
                         (`wayexpand setup`)"
                    }
                ),
            ),
            RouteFit::Refused(limit) => {
                explanation.push("output route", CheckStatus::Fail, limit.message(mode))
            }
        }
    }
}

/// The name of an easily pasted, invisible or look-alike character.
fn invisible_name(character: char) -> Option<&'static str> {
    Some(match character {
        '\u{00A0}' => "a no-break space",
        '\u{202F}' => "a narrow no-break space",
        '\u{2007}' => "a figure space",
        '\u{2009}' => "a thin space",
        '\u{200B}' => "a zero-width space",
        '\u{200C}' => "a zero-width non-joiner",
        '\u{200D}' => "a zero-width joiner",
        '\u{2060}' => "a word joiner",
        '\u{FEFF}' => "a byte-order mark",
        '\u{00AD}' => "a soft hyphen",
        '\u{2018}' | '\u{2019}' => "a curly single quote",
        '\u{201C}' | '\u{201D}' => "a curly double quote",
        '\u{2013}' => "an en dash",
        '\u{2014}' => "an em dash",
        _ => return None,
    })
}

/// Name an invisible or look-alike character with its code point; any other
/// character is described without revealing it, since explanations never
/// include replacement text.
fn describe_non_ascii(character: char) -> String {
    match invisible_name(character) {
        Some(name) => format!("{name} (U+{:04X})", u32::from(character)),
        None => "a non-ASCII character".to_owned(),
    }
}

fn explanation_with_policy(
    engine: &ExpansionEngine,
    mut explanation: Explanation,
    expansion: &crate::ExpansionConfig,
    backend: &str,
) -> Explanation {
    let size = expansion.replacement.len();
    match engine.runtime_policy.expansion_policy_violation(
        size,
        expansion.command.is_some(),
        backend,
    ) {
        Some(violation) if engine.runtime_policy.safe_mode => {
            explanation.push("policy", CheckStatus::Fail, violation);
        }
        Some(violation) => explanation.push(
            "policy",
            CheckStatus::Warn,
            format!("{violation} (audit mode: reported, not blocked)"),
        ),
        None => explanation.push(
            "policy",
            CheckStatus::Pass,
            "allowed by organization policy",
        ),
    }
    explanation
}
