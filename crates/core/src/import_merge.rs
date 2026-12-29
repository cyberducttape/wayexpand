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

/// Merge `imported` into `current` without replacing anything the library
/// already has. Returns the merged configuration, what happened, and the
/// snippets that were added.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> Config {
        Config::parse(text).unwrap()
    }

    fn triggers(expansions: &[ExpansionConfig]) -> Vec<&str> {
        expansions
            .iter()
            .map(|expansion| expansion.trigger.as_str())
            .collect()
    }

    /// WX-1229-04 regression matrix for the shared import merge used by
    /// the CLI and the GUI.
    #[test]
    fn conflicts_are_skipped_one_by_one_and_unrelated_snippets_are_added() {
        let library = config(
            "[[expansion]]\ntrigger = ';sig'\nreplacement = 'Best'\npropagate_case = true\n\n\
             [[expansion]]\ntrigger = ';addr'\nreplacement = 'Main St'\naliases = [';address']\n\n\
             [[expansion]]\ntrigger = ';off'\nreplacement = 'disabled'\nenabled = false\naliases = [';offalias']\n",
        );
        let layer = config("[[expansion]]\ntrigger = ';team'\nreplacement = 'pack'\n");
        let imported = config(
            // Identical duplicate of an existing snippet: not a conflict.
            "[[expansion]]\ntrigger = ';sig'\nreplacement = 'Best'\npropagate_case = true\n\n\
             # Its alias is an existing trigger.\n\
             [[expansion]]\ntrigger = ';home'\nreplacement = 'x'\naliases = [';addr']\n\n\
             # Its trigger is an existing alias.\n\
             [[expansion]]\ntrigger = ';address'\nreplacement = 'y'\n\n\
             # The trigger of a disabled snippet stays reserved.\n\
             [[expansion]]\ntrigger = ';off'\nreplacement = 'z'\n\n\
             # A disabled snippet's alias is not served, so it is free.\n\
             [[expansion]]\ntrigger = ';offalias'\nreplacement = 'free'\n\n\
             # Another layer's trigger, with different text.\n\
             [[expansion]]\ntrigger = ';team'\nreplacement = 'mine'\n\n\
             # Case matters without propagate_case on the library side.\n\
             [[expansion]]\ntrigger = ';Team'\nreplacement = 'capital'\n\n\
             # Includes a conflicting trigger, so it would expand the\n\
             # library's text: left out.\n\
             [[expansion]]\ntrigger = ';both'\nreplacement = '{{snippet:;team}} and more'\n\n\
             # Unrelated and valid.\n\
             [[expansion]]\ntrigger = ';new'\nreplacement = 'new'\n",
        );
        let (merged, stats, added) =
            merge_imported_expansions_beside_layers(&library, &layer.expansion, &imported);
        assert_eq!(triggers(&added), [";offalias", ";Team", ";new"]);
        assert_eq!(stats.added, 3);
        assert_eq!(stats.identical_duplicates, 1);
        assert_eq!(stats.conflicts_kept, 5);
        // Existing snippets are preserved exactly, layers are not copied
        // into the primary, and the result validates.
        assert_eq!(&merged.expansion[..3], &library.expansion[..]);
        assert!(!triggers(&merged.expansion).contains(&";team"));
        merged.validate().unwrap();

        // A case variant the library generates for `;sig` (propagate_case)
        // conflicts; the same spelling of a snippet without it does not.
        let imported = config(
            "[[expansion]]\ntrigger = ';SIG'\nreplacement = 'shouting'\n\n\
             [[expansion]]\ntrigger = ';ADDR'\nreplacement = 'loud address'\n",
        );
        let (_, stats, added) = merge_imported_expansions_beside_layers(&library, &[], &imported);
        assert_eq!(triggers(&added), [";ADDR"]);
        assert_eq!(stats.conflicts_kept, 1);

        // Two imported snippets that conflict with each other: the first
        // wins, the second is skipped, the rest still go in.
        // (A converter can produce this; a parsed file could not hold it.)
        let mut imported = config(
            "[[expansion]]\ntrigger = ';dup'\nreplacement = 'first'\n\n\
             [[expansion]]\ntrigger = ';fine'\nreplacement = 'fine'\n",
        );
        let mut second = config("[[expansion]]\ntrigger = ';dup'\nreplacement = 'second'\n");
        imported.expansion.insert(1, second.expansion.remove(0));
        let (merged, stats, added) =
            merge_imported_expansions_beside_layers(&library, &[], &imported);
        assert_eq!(triggers(&added), [";dup", ";fine"]);
        assert_eq!((stats.added, stats.conflicts_kept), (2, 1));
        assert_eq!(added[0].replacement, "first");
        merged.validate().unwrap();
    }
}
