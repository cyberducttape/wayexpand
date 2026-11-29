//! Shared clipboard decisions for rendered snippet content.

use crate::{OrganizationPolicy, SnippetLibrary};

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
    let mut class = ClipboardContentClass::public_text();
    if command_backed {
        class.mark_unclassified();
        return class;
    }
    let mut visiting = std::collections::HashSet::new();
    classify_template(template, snippets, &mut visiting, 0, &mut class);
    class
}

fn classify_template(
    template: &str,
    snippets: &SnippetLibrary,
    visiting: &mut std::collections::HashSet<String>,
    depth: usize,
    class: &mut ClipboardContentClass,
) {
    if depth > 8 {
        class.mark_unclassified();
        return;
    }
    for variable in crate::template::parsed_template_variables(template) {
        match variable {
            crate::template::ParsedTemplateVariable::Clipboard => {
                class.clipboard_dependent = true;
            }
            crate::template::ParsedTemplateVariable::Environment => {
                class.secret_dependent = true;
            }
            crate::template::ParsedTemplateVariable::SessionContext => {
                // Host/session context has no explicit sensitivity
                // declaration in the template schema. Keep it out of manual
                // clipboard export until it can be classified.
                class.mark_unclassified();
            }
            crate::template::ParsedTemplateVariable::Snippet(trigger) => {
                if !visiting.insert(trigger.to_owned()) {
                    class.mark_unclassified();
                    continue;
                }
                if let Some(included) = snippets.get(&trigger) {
                    classify_template(included, snippets, visiting, depth + 1, class);
                } else {
                    class.mark_unclassified();
                }
                visiting.remove(&trigger);
            }
            crate::template::ParsedTemplateVariable::FormField
            | crate::template::ParsedTemplateVariable::Other => {}
            crate::template::ParsedTemplateVariable::Invalid => class.mark_unclassified(),
        }
    }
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
