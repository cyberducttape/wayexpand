//! Shared clipboard decisions for rendered snippet content.

use crate::{OrganizationPolicy, SnippetLibrary};
use std::collections::{HashMap, HashSet};

const MAX_CLIPBOARD_ANALYSIS_OPERATIONS: usize = 250_000;

/// Privacy-relevant origins retained with rendered replacement text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardContentClass {
    clipboard_dependent: bool,
    secret_dependent: bool,
    unclassified: bool,
}

impl Default for ClipboardContentClass {
    fn default() -> Self {
        Self {
            clipboard_dependent: false,
            secret_dependent: false,
            unclassified: true,
        }
    }
}

impl ClipboardContentClass {
    /// A template with no clipboard, secret, or unresolved external origin.
    pub const fn public_text() -> Self {
        Self {
            clipboard_dependent: false,
            secret_dependent: false,
            unclassified: false,
        }
    }

    /// Whether rendered content may be copied as a manual snippet fallback.
    pub const fn is_safe_for_manual_export(self) -> bool {
        !self.clipboard_dependent && !self.secret_dependent && !self.unclassified
    }

    pub const fn uses_clipboard(self) -> bool {
        self.clipboard_dependent
    }

    pub const fn uses_secret(self) -> bool {
        self.secret_dependent
    }

    pub const fn is_classified(self) -> bool {
        !self.unclassified
    }

    pub(crate) fn mark_unclassified(&mut self) {
        self.unclassified = true;
    }

    fn merge(&mut self, other: Self) {
        self.clipboard_dependent |= other.clipboard_dependent;
        self.secret_dependent |= other.secret_dependent;
        self.unclassified |= other.unclassified;
    }
}

/// Memoized privacy analysis tied to one immutable snippet library. Engines
/// build one with each validated configuration generation and retain the
/// resolved class for every expansion, keeping include traversal off the
/// input path.
pub(crate) struct ClipboardClassificationIndex<'a> {
    snippets: &'a SnippetLibrary,
    memo: HashMap<(String, usize), ClipboardContentClass>,
    visiting: HashSet<String>,
    remaining_operations: usize,
}

impl<'a> ClipboardClassificationIndex<'a> {
    pub(crate) fn new(snippets: &'a SnippetLibrary) -> Self {
        Self {
            snippets,
            memo: HashMap::new(),
            visiting: HashSet::new(),
            remaining_operations: MAX_CLIPBOARD_ANALYSIS_OPERATIONS,
        }
    }

    pub(crate) fn classify(
        &mut self,
        template: &str,
        command_backed: bool,
    ) -> ClipboardContentClass {
        let mut class = ClipboardContentClass::public_text();
        if command_backed {
            class.mark_unclassified();
            return class;
        }
        self.classify_template(template, 0, &mut class);
        class
    }

    fn classify_snippet(&mut self, trigger: &str, depth: usize) -> ClipboardContentClass {
        if depth > crate::template::MAX_INCLUDE_DEPTH {
            return unclassified();
        }
        let key = (trigger.to_owned(), depth);
        if let Some(class) = self.memo.get(&key) {
            return *class;
        }
        if !self.visiting.insert(trigger.to_owned()) {
            return unclassified();
        }
        let mut class = ClipboardContentClass::public_text();
        match self.snippets.get(trigger) {
            Some(included) => self.classify_template(included, depth, &mut class),
            None => class.mark_unclassified(),
        }
        self.visiting.remove(trigger);
        self.memo.insert(key, class);
        class
    }

    fn classify_template(
        &mut self,
        template: &str,
        depth: usize,
        class: &mut ClipboardContentClass,
    ) {
        if depth > crate::template::MAX_INCLUDE_DEPTH {
            class.mark_unclassified();
            return;
        }
        let mut completed = true;
        crate::template::visit_parsed_template_variables(template, |variable| {
            if self.remaining_operations == 0 {
                completed = false;
                return false;
            }
            self.remaining_operations -= 1;
            match variable {
                crate::template::ParsedTemplateVariable::Clipboard => {
                    class.clipboard_dependent = true;
                }
                crate::template::ParsedTemplateVariable::Environment => {
                    class.secret_dependent = true;
                }
                crate::template::ParsedTemplateVariable::SessionContext => {
                    // Host/session context has no explicit sensitivity
                    // declaration in the template schema. Keep it out of
                    // manual clipboard export until classified.
                    class.mark_unclassified();
                }
                crate::template::ParsedTemplateVariable::Snippet(trigger) => {
                    let included = self.classify_snippet(&trigger, depth + 1);
                    class.merge(included);
                }
                crate::template::ParsedTemplateVariable::FormField
                | crate::template::ParsedTemplateVariable::Cursor
                | crate::template::ParsedTemplateVariable::Other => {}
                crate::template::ParsedTemplateVariable::Invalid => class.mark_unclassified(),
            }
            true
        });
        if !completed {
            class.mark_unclassified();
        }
    }
}

fn unclassified() -> ClipboardContentClass {
    let mut class = ClipboardContentClass::public_text();
    class.mark_unclassified();
    class
}

/// Distinguishes a user-directed copy from previews and delivery through a
/// temporary clipboard transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardAction {
    ManualSnippetExport { verified_target: bool },
    Preview,
    TemporaryDelivery { verified_target: bool },
}

/// Classify a template, recursively following static snippet includes.
/// Unresolved or recursive includes and command output remain unclassified.
pub fn classify_clipboard_content(
    template: &str,
    snippets: &SnippetLibrary,
    command_backed: bool,
) -> ClipboardContentClass {
    ClipboardClassificationIndex::new(snippets).classify(template, command_backed)
}

/// The shared authorization decision for clipboard-related snippet surfaces.
/// Manual exports require a safe template and policy permission. Previews
/// never read clipboard/secret values. Temporary delivery is governed by its
/// output-target checkpoint and clipboard snapshot rules, not manual-export
/// policy.
pub fn clipboard_action_allowed(
    policy: &OrganizationPolicy,
    class: ClipboardContentClass,
    action: ClipboardAction,
) -> bool {
    let verified_required = policy
        .effective_enforcement_policy()
        .require_verified_insert_target;
    match action {
        ClipboardAction::ManualSnippetExport { verified_target } => {
            class.is_safe_for_manual_export() && (!verified_required || verified_target)
        }
        ClipboardAction::Preview => class.is_safe_for_manual_export(),
        ClipboardAction::TemporaryDelivery { verified_target } => {
            !verified_required || verified_target
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_follows_includes_and_detects_private_sources() {
        let snippets = SnippetLibrary::from([
            ("safe".into(), "ordinary text".into()),
            ("private".into(), "{{env:API_TOKEN}}".into()),
            ("nested".into(), "{{snippet:private}}".into()),
        ]);
        assert!(
            classify_clipboard_content("{{snippet:safe}}", &snippets, false)
                .is_safe_for_manual_export()
        );
        assert!(
            !classify_clipboard_content("{{snippet:nested}}", &snippets, false)
                .is_safe_for_manual_export()
        );
        assert!(
            !classify_clipboard_content("{{clipboard}}", &snippets, false)
                .is_safe_for_manual_export()
        );
        assert!(
            !classify_clipboard_content("{{secret}}", &snippets, false).is_safe_for_manual_export()
        );
        assert!(!classify_clipboard_content("static", &snippets, true).is_safe_for_manual_export());
    }

    #[test]
    fn classification_memoizes_branching_include_graphs() {
        let mut snippets = SnippetLibrary::new();
        for level in 0..7 {
            snippets.insert(
                format!("t{level}"),
                format!("{{{{snippet:t{}}}}}", level + 1).repeat(10).into(),
            );
        }
        snippets.insert("t7".into(), "{{env:TOKEN}}".into());

        let class = classify_clipboard_content("{{snippet:t0}}", &snippets, false);
        assert!(class.uses_secret());
        assert!(!class.is_safe_for_manual_export());
    }

    #[test]
    fn shell_quoting_preserves_context_and_environment_classification() {
        let snippets = SnippetLibrary::default();
        for template in ["{{context:remote_host}}", "{{shellq:context:remote_host}}"] {
            let class = classify_clipboard_content(template, &snippets, false);
            assert!(!class.is_classified(), "{template}");
            assert!(!class.is_safe_for_manual_export(), "{template}");
        }
        for template in ["{{env:TARGET}}", "{{shellq:env:TARGET}}"] {
            let class = classify_clipboard_content(template, &snippets, false);
            assert!(class.uses_secret(), "{template}");
            assert!(!class.is_safe_for_manual_export(), "{template}");
        }
    }

    #[test]
    fn action_purpose_separates_export_preview_and_temporary_delivery() {
        let policy = OrganizationPolicy {
            safe_mode: true,
            require_verified_insert_target: true,
            ..OrganizationPolicy::default()
        };
        let public = ClipboardContentClass::public_text();
        assert!(!clipboard_action_allowed(
            &policy,
            public,
            ClipboardAction::ManualSnippetExport {
                verified_target: false
            }
        ));
        assert!(clipboard_action_allowed(
            &policy,
            public,
            ClipboardAction::ManualSnippetExport {
                verified_target: true
            }
        ));
        assert!(clipboard_action_allowed(
            &policy,
            ClipboardContentClass {
                clipboard_dependent: true,
                ..public
            },
            ClipboardAction::TemporaryDelivery {
                verified_target: true
            }
        ));
    }
}
