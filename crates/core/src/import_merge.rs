//! Merging imported snippets into an existing library. Shared by the CLI's
//! `import --add` and the GUI's import screen so both keep the same rules.

use std::collections::{HashMap, HashSet};

use crate::{Config, ExpansionConfig};

/// What [`merge_imported_expansions`] did with the imported snippets.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ImportMergeStats {
    /// Snippets added to the library.
    pub added: usize,
    /// Snippets the library already has with the same content.
    pub identical_duplicates: usize,
    /// Snippets left out because the library defines the trigger (or
    /// identity) differently, or because they include such a trigger.
    pub conflicts_kept: usize,
}

/// Merge `imported` into `current` without replacing anything the library
/// already has. Returns the merged configuration, what happened, and the
/// snippets that were added.
/// [`merge_imported_expansions`] for a library served with other layers:
/// `layer_expansions` count as existing snippets (an imported trigger one
/// of them defines is a conflict), but only `current` and the added
/// snippets are returned, since the layers live in other files.
pub fn merge_imported_expansions_beside_layers(
    current: &Config,
    layer_expansions: &[ExpansionConfig],
    imported: &Config,
) -> (Config, ImportMergeStats, Vec<ExpansionConfig>) {
    let mut combined = current.clone();
    combined.expansion.extend(layer_expansions.iter().cloned());
    let (_, stats, added) = merge_imported_expansions(&combined, imported);
    let mut merged = current.clone();
    merged.expansion.extend(added.iter().cloned());
    (merged, stats, added)
}

pub fn merge_imported_expansions(
    current: &Config,
    imported: &Config,
) -> (Config, ImportMergeStats, Vec<ExpansionConfig>) {
    let mut merged = current.clone();
    let mut stats = ImportMergeStats::default();
    let mut by_id = HashMap::new();
    let mut by_trigger = HashMap::new();
    let mut by_effective_trigger = HashMap::new();
    for (index, existing) in merged.expansion.iter().enumerate() {
        by_id.entry(existing.id.clone()).or_insert(index);
        by_trigger.entry(existing.trigger.clone()).or_insert(index);
        if existing.enabled {
            for trigger in existing.effective_triggers() {
                by_effective_trigger.entry(trigger).or_insert(index);
            }
        }
    }

    let mut added = Vec::new();
    // Triggers whose imported definition was not added because the library
    // already defines them differently.
    let mut shadowed = HashSet::new();
    for candidate in &imported.expansion {
        let candidate_triggers = candidate.effective_triggers();
        let mut matching_index: Option<usize> = None;
        let mut consider = |index| {
            matching_index = Some(matching_index.map_or(index, |current| current.min(index)));
        };
        if let Some(&index) = by_id.get(&candidate.id) {
            consider(index);
        }
        if let Some(&index) = by_trigger.get(&candidate.trigger) {
            consider(index);
        }
        if candidate.enabled {
            for trigger in &candidate_triggers {
                if let Some(&index) = by_effective_trigger.get(trigger) {
                    consider(index);
                }
            }
        }

        match matching_index.and_then(|index| merged.expansion.get(index)) {
            Some(existing) if same_expansion_content(existing, candidate) => {
                stats.identical_duplicates += 1;
            }
            Some(_) => {
                stats.conflicts_kept += 1;
                shadowed.extend(candidate_triggers);
            }
            None => {
                let index = merged.expansion.len();
                merged.expansion.push(candidate.clone());
                by_id.entry(candidate.id.clone()).or_insert(index);
                by_trigger.entry(candidate.trigger.clone()).or_insert(index);
                if candidate.enabled {
                    for trigger in candidate_triggers {
                        by_effective_trigger.entry(trigger).or_insert(index);
                    }
                }
                added.push(candidate.clone());
                stats.added += 1;
            }
        }
    }
    // An added snippet that includes a shadowed trigger would expand the
    // library's definition instead of the imported one. Leave it out as a
    // conflict too; that can shadow what includes it, so repeat until stable.
    loop {
        let stranded: Vec<String> = added
            .iter()
            .filter(|expansion| includes_any(expansion, &shadowed))
            .map(|expansion| expansion.id.clone())
            .collect();
        if stranded.is_empty() {
            break;
        }
        for expansion in added
            .iter()
            .filter(|expansion| stranded.contains(&expansion.id))
        {
            shadowed.extend(expansion.effective_triggers());
        }
        added.retain(|expansion| !stranded.contains(&expansion.id));
        let before = merged.expansion.len();
        let kept = current.expansion.len();
        let mut index = 0;
        merged.expansion.retain(|expansion| {
            let keep = index < kept || !stranded.contains(&expansion.id);
            index += 1;
            keep
        });
        let removed = before - merged.expansion.len();
        stats.added -= removed;
        stats.conflicts_kept += removed;
    }
    (merged, stats, added)
}

fn same_expansion_content(left: &ExpansionConfig, right: &ExpansionConfig) -> bool {
    let mut left_without_identity = left.clone();
    left_without_identity.id = right.id.clone();
    left_without_identity == *right
}

/// Whether `expansion`'s replacement includes (`{{snippet:...}}`) any of
/// `triggers`.
fn includes_any(expansion: &ExpansionConfig, triggers: &HashSet<String>) -> bool {
    expansion.command.is_none()
        && crate::template_variables(&expansion.replacement)
            .into_iter()
            .filter_map(|name| name.strip_prefix("snippet:"))
            .any(|trigger| triggers.contains(trigger.trim()))
}
