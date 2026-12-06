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

/// Static capabilities referenced by a compiled template dependency graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TemplateCapability {
    Clipboard,
    Environment,
    Forms,
    SessionContext,
}

impl TemplateCapability {
    const ALL: [Self; 4] = [
        Self::Clipboard,
        Self::Environment,
        Self::Forms,
        Self::SessionContext,
    ];

    const fn bit(self) -> u8 {
        match self {
            Self::Clipboard => 1 << 0,
            Self::Environment => 1 << 1,
            Self::Forms => 1 << 2,
            Self::SessionContext => 1 << 3,
        }
    }

    pub const fn manifest_name(self) -> &'static str {
        match self {
            Self::Clipboard => "clipboard",
            Self::Environment => "env",
            Self::Forms => "forms",
            Self::SessionContext => "session_context",
        }
    }
}

/// Compact set of static template capabilities. Its storage stays constant
/// size regardless of how many snippets or expansions share a dependency.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CapabilitySet(u8);

impl CapabilitySet {
    pub const fn contains(self, capability: TemplateCapability) -> bool {
        self.0 & capability.bit() != 0
    }

    pub fn iter(self) -> impl Iterator<Item = TemplateCapability> {
        TemplateCapability::ALL
            .into_iter()
            .filter(move |capability| self.contains(*capability))
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Generation-stable properties of one template and its static snippet
/// includes. Dynamic values are deliberately not rendered or cached here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateDependencyMetadata {
    pub clipboard_class: ClipboardContentClass,
    pub required_capabilities: CapabilitySet,
    pub maximum_include_depth: usize,
    /// False when include resolution, cycle detection, parsing, or the
    /// bounded analysis budget prevented a complete dependency result.
    pub complete: bool,
}

#[derive(Clone)]
struct DependencyAnalysis {
    clipboard_class: ClipboardContentClass,
    required_capabilities: u8,
    maximum_include_depth: usize,
    complete: bool,
    depth_exceeded: bool,
}

impl DependencyAnalysis {
    fn public_text() -> Self {
        Self {
            clipboard_class: ClipboardContentClass::public_text(),
            required_capabilities: 0,
            maximum_include_depth: 0,
            complete: true,
            depth_exceeded: false,
        }
    }

    fn merge(&mut self, other: Self) {
        self.clipboard_class.merge(other.clipboard_class);
        self.required_capabilities |= other.required_capabilities;
        self.maximum_include_depth = self.maximum_include_depth.max(other.maximum_include_depth);
        self.complete &= other.complete;
        self.depth_exceeded |= other.depth_exceeded;
    }

    fn into_metadata(self, command_backed: bool) -> TemplateDependencyMetadata {
        let mut clipboard_class = self.clipboard_class;
        if command_backed || !self.complete {
            clipboard_class.mark_unclassified();
        }
        TemplateDependencyMetadata {
            clipboard_class,
            required_capabilities: CapabilitySet(self.required_capabilities),
            maximum_include_depth: self.maximum_include_depth,
            complete: self.complete,
        }
    }
}

/// Memoized static dependency analysis tied to one immutable snippet library.
/// Validation runs it once per generation; engine, picker, and pack consumers
/// reuse the resulting properties without recursively reparsing includes.
pub(crate) struct TemplateDependencyIndex<'a> {
    snippets: &'a SnippetLibrary,
    memo: HashMap<String, DependencyAnalysis>,
    visiting: HashSet<String>,
    remaining_operations: usize,
    budget_exhausted: bool,
}

impl<'a> TemplateDependencyIndex<'a> {
    pub(crate) fn new(snippets: &'a SnippetLibrary) -> Self {
        Self {
            snippets,
            memo: HashMap::new(),
            visiting: HashSet::new(),
            remaining_operations: MAX_CLIPBOARD_ANALYSIS_OPERATIONS,
            budget_exhausted: false,
        }
    }

    pub(crate) const fn budget_exhausted(&self) -> bool {
        self.budget_exhausted
    }

    pub(crate) fn analyze(
        &mut self,
        template: &str,
        command_backed: bool,
    ) -> TemplateDependencyMetadata {
        let analysis = self.analyze_template(template, crate::template::MAX_INCLUDE_DEPTH);
        analysis.into_metadata(command_backed)
    }

    fn analyze_snippet(&mut self, trigger: &str, remaining_depth: usize) -> DependencyAnalysis {
        if remaining_depth == 0 {
            let mut analysis = DependencyAnalysis::public_text();
            analysis.complete = false;
            analysis.depth_exceeded = true;
            analysis.clipboard_class.mark_unclassified();
            return analysis;
        }
        if let Some(analysis) = self.memo.get(trigger) {
            let mut analysis = analysis.clone();
            if analysis.maximum_include_depth > remaining_depth {
                analysis.complete = false;
                analysis.depth_exceeded = true;
                analysis.clipboard_class.mark_unclassified();
            }
            return analysis;
        }
        if !self.visiting.insert(trigger.to_owned()) {
            let mut analysis = DependencyAnalysis::public_text();
            analysis.complete = false;
            analysis.clipboard_class.mark_unclassified();
            return analysis;
        }
        let mut analysis = match self.snippets.get(trigger) {
            Some(included) => self.analyze_template(included, remaining_depth - 1),
            None => {
                let mut unresolved = DependencyAnalysis::public_text();
                unresolved.complete = false;
                unresolved.clipboard_class.mark_unclassified();
                unresolved
            }
        };
        self.visiting.remove(trigger);
        analysis.maximum_include_depth = analysis.maximum_include_depth.saturating_add(1);
        if analysis.maximum_include_depth > remaining_depth {
            analysis.complete = false;
            analysis.depth_exceeded = true;
            analysis.clipboard_class.mark_unclassified();
        }
        // A depth-truncated result depends on the caller's remaining depth;
        // never memoize it as if it described the complete dependency graph.
        if !analysis.depth_exceeded {
            self.memo.insert(trigger.to_owned(), analysis.clone());
        }
        analysis
    }

    fn analyze_template(&mut self, template: &str, remaining_depth: usize) -> DependencyAnalysis {
        let mut analysis = DependencyAnalysis::public_text();
        let mut completed = true;
        crate::template::visit_parsed_template_variables(template, |variable| {
            if self.remaining_operations == 0 {
                completed = false;
                self.budget_exhausted = true;
                return false;
            }
            self.remaining_operations -= 1;
            match variable {
                crate::template::ParsedTemplateVariable::Clipboard => {
                    analysis.clipboard_class.clipboard_dependent = true;
                    analysis.required_capabilities |= TemplateCapability::Clipboard.bit();
                }
                crate::template::ParsedTemplateVariable::Environment => {
                    analysis.clipboard_class.secret_dependent = true;
                    analysis.required_capabilities |= TemplateCapability::Environment.bit();
                }
                crate::template::ParsedTemplateVariable::SessionContext => {
                    // Host/session context has no explicit sensitivity
                    // declaration in the template schema. Keep it out of
                    // manual clipboard export until classified.
                    analysis.clipboard_class.mark_unclassified();
                    analysis.required_capabilities |= TemplateCapability::SessionContext.bit();
                }
                crate::template::ParsedTemplateVariable::Snippet(trigger) => {
                    if remaining_depth == 0 {
                        analysis.complete = false;
                        analysis.depth_exceeded = true;
                        analysis.clipboard_class.mark_unclassified();
                        return true;
                    }
                    let nested = self.analyze_snippet(&trigger, remaining_depth);
                    analysis.merge(nested);
                }
                crate::template::ParsedTemplateVariable::FormField => {
                    analysis.required_capabilities |= TemplateCapability::Forms.bit();
                }
                crate::template::ParsedTemplateVariable::Cursor
                | crate::template::ParsedTemplateVariable::Other => {}
                crate::template::ParsedTemplateVariable::Invalid => {
                    analysis.complete = false;
                    analysis.clipboard_class.mark_unclassified();
                }
            }
            true
        });
        if !completed {
            analysis.complete = false;
            analysis.clipboard_class.mark_unclassified();
        }
        analysis
    }
}

/// Distinguishes a user-directed copy from previews and delivery through a
/// temporary clipboard transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardAction {
    ManualSnippetExport {
        verified_focus: bool,
    },
    Preview,
    /// The focused window may be verified by the output checkpoint, but the
    /// compositor does not authenticate which client reads this selection.
    /// A transfer observation therefore never means verified application
    /// insertion.
    TemporaryDelivery {
        verified_focus: bool,
    },
}

/// Classify a template, recursively following static snippet includes.
/// Unresolved or recursive includes and command output remain unclassified.
pub fn classify_clipboard_content(
    template: &str,
    snippets: &SnippetLibrary,
    command_backed: bool,
) -> ClipboardContentClass {
    TemplateDependencyIndex::new(snippets)
        .analyze(template, command_backed)
        .clipboard_class
}

/// The shared authorization decision for clipboard-related snippet surfaces.
/// Manual exports require a safe template and policy permission. Previews
/// never read clipboard/secret values. Temporary delivery has a verified-focus
/// checkpoint but an unauthenticated clipboard consumer; secret-dependent
/// content therefore needs an explicit organization grant.
pub fn clipboard_action_allowed(
    policy: &OrganizationPolicy,
    class: ClipboardContentClass,
    action: ClipboardAction,
) -> bool {
    let enforcement = policy.effective_enforcement_policy();
    let verified_required = enforcement.require_verified_insert_target;
    match action {
        ClipboardAction::ManualSnippetExport { verified_focus } => {
            class.is_safe_for_manual_export() && (!verified_required || verified_focus)
        }
        ClipboardAction::Preview => class.is_safe_for_manual_export(),
        ClipboardAction::TemporaryDelivery { verified_focus } => {
            (!verified_required || verified_focus)
                && (!class.uses_secret() || enforcement.allow_secret_clipboard_delivery)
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
    fn analyzer_stops_deep_acyclic_inputs_before_unbounded_recursion() {
        let mut snippets = SnippetLibrary::new();
        for index in 0..10_000 {
            snippets.insert(
                format!("node{index}"),
                format!("{{{{snippet:node{}}}}}", index + 1).into(),
            );
        }
        snippets.insert("node10000".into(), "ordinary text".into());

        let class = classify_clipboard_content("{{snippet:node0}}", &snippets, false);
        assert!(!class.is_safe_for_manual_export());
        assert!(!class.is_classified());
    }

    #[test]
    fn memoized_analysis_respects_each_callers_remaining_depth() {
        let mut snippets = SnippetLibrary::new();
        snippets.insert("shared".into(), "{{snippet:a}}".into());
        snippets.insert("a".into(), "{{snippet:b}}".into());
        snippets.insert("b".into(), "ordinary text".into());
        for index in 0..6 {
            snippets.insert(
                format!("deep{index}"),
                format!("{{{{snippet:deep{}}}}}", index + 1).into(),
            );
        }
        snippets.insert("deep6".into(), "{{snippet:shared}}".into());

        let mut index = TemplateDependencyIndex::new(&snippets);
        assert!(index
            .analyze("{{snippet:shared}}", false)
            .clipboard_class
            .is_safe_for_manual_export());
        assert!(!index
            .analyze("{{snippet:deep0}}", false)
            .clipboard_class
            .is_safe_for_manual_export());
        assert!(index
            .analyze("{{snippet:shared}}", false)
            .clipboard_class
            .is_safe_for_manual_export());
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
    fn dependency_metadata_resolves_bounded_properties_once_per_graph() {
        let snippets = SnippetLibrary::from([
            ("header".into(), "{{snippet:details}}".into()),
            ("details".into(), "{{shellq:env:TARGET}}".into()),
        ]);
        let mut index = TemplateDependencyIndex::new(&snippets);
        let metadata = index.analyze(
            "{{snippet:header}} {{field:name}} {{clipboard}} {{shellq:context:remote_host}}",
            false,
        );

        assert!(metadata.complete);
        assert_eq!(metadata.maximum_include_depth, 2);
        assert_eq!(
            metadata.required_capabilities.iter().collect::<Vec<_>>(),
            vec![
                TemplateCapability::Clipboard,
                TemplateCapability::Environment,
                TemplateCapability::Forms,
                TemplateCapability::SessionContext,
            ]
        );
        assert!(metadata.clipboard_class.uses_clipboard());
        assert!(metadata.clipboard_class.uses_secret());
        assert!(!metadata.clipboard_class.is_classified());
    }

    #[test]
    fn shared_include_metadata_stays_constant_size_per_expansion() {
        let mut snippets = SnippetLibrary::new();
        snippets.insert("shared".into(), "{{env:TOKEN}}".into());
        let roots = 1_000;
        for index in 0..roots {
            snippets.insert(format!("root{index}"), "{{snippet:shared}}".into());
        }

        let mut index = TemplateDependencyIndex::new(&snippets);
        let metadata: Vec<_> = (0..roots)
            .map(|root| index.analyze(&format!("{{{{snippet:root{root}}}}}"), false))
            .collect();

        assert_eq!(metadata.len(), roots);
        assert!(
            metadata.iter().all(|item| {
                item.complete
                    && item.maximum_include_depth == 2
                    && item.clipboard_class.uses_secret()
            }),
            "unexpected metadata: {:?}",
            metadata.first()
        );
        assert_eq!(std::mem::size_of::<CapabilitySet>(), 1);
        assert!(std::mem::size_of::<TemplateDependencyMetadata>() <= 32);
        assert_eq!(
            index.memo.len(),
            roots + 1,
            "shared dependencies should be analyzed once, with constant-size memo entries"
        );
        assert!(std::mem::size_of::<DependencyAnalysis>() <= 32);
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
                verified_focus: false
            }
        ));
        assert!(clipboard_action_allowed(
            &policy,
            public,
            ClipboardAction::ManualSnippetExport {
                verified_focus: true
            }
        ));
        assert!(clipboard_action_allowed(
            &policy,
            ClipboardContentClass {
                clipboard_dependent: true,
                ..public
            },
            ClipboardAction::TemporaryDelivery {
                verified_focus: true
            }
        ));
    }
}
