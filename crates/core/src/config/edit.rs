//! Format-preserving mutations of validated configuration snapshots.

use super::*;
use serde::Serialize;
use std::collections::HashMap;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value};

pub(super) fn render_mutation(
    source: &str,
    mutation: ConfigMutation,
) -> Result<(String, Config), ConfigError> {
    let mut document = parse_document(source)?;
    apply_mutation(&mut document, mutation)?;
    validate_mutated_document(document)
}

/// Apply mutations to one in-memory document. Batches deliberately do not
/// validate intermediate states; only `render_mutation` validates the final
/// document after every operation has been applied.
fn apply_mutation(document: &mut DocumentMut, mutation: ConfigMutation) -> Result<(), ConfigError> {
    match mutation {
        ConfigMutation::Batch(mutations) => {
            for mutation in mutations {
                apply_mutation(document, mutation)?;
            }
        }
        ConfigMutation::ReplaceConfig(updated) => replace_config(document, &updated)?,
        setting @ (ConfigMutation::SetSetting { .. } | ConfigMutation::InheritSetting { .. }) => {
            apply_setting_mutation(document, setting)?;
        }
        ConfigMutation::UpdateSnippet(updated) => {
            let mut config = parse_config_unvalidated(&document.to_string())?;
            let snippet = config
                .expansion
                .iter_mut()
                .find(|snippet| snippet.id == updated.id)
                .ok_or(ConfigError::FormatPreservingEdit)?;
            *snippet = updated;
            replace_config(document, &config)?;
        }
        ConfigMutation::AddSnippet(snippet) => {
            let mut config = parse_config_unvalidated(&document.to_string())?;
            config.expansion.push(snippet);
            replace_config(document, &config)?;
        }
        ConfigMutation::RemoveSnippet { id } => {
            let mut config = parse_config_unvalidated(&document.to_string())?;
            let previous_len = config.expansion.len();
            config.expansion.retain(|snippet| snippet.id != id);
            if config.expansion.len() == previous_len {
                return Err(ConfigError::FormatPreservingEdit);
            }
            replace_config(document, &config)?;
        }
        ConfigMutation::AssignMissingIds => {
            let source = document.to_string();
            let config = parse_config_unvalidated(&source)?;
            let rendered = super::add_missing_expansion_ids(&source, &config)?;
            *document = parse_document(&rendered)?;
        }
        ConfigMutation::RestoreSource { source } => {
            *document = parse_document(&source.0)?;
        }
    }
    Ok(())
}

fn replace_config(document: &mut DocumentMut, updated: &Config) -> Result<(), ConfigError> {
    let replacement = render_preserving_source_unvalidated(updated, &document.to_string())?;
    let reparsed = parse_config_unvalidated(&replacement.to_string())?;
    if reparsed != *updated {
        return Err(ConfigError::FormatPreservingEdit);
    }
    *document = replacement;
    Ok(())
}

fn apply_setting_mutation(
    document: &mut DocumentMut,
    mutation: ConfigMutation,
) -> Result<(), ConfigError> {
    match mutation {
        ConfigMutation::SetSetting { key, value } => {
            let item = serialize_item(&value)?;
            settings_table_mut(document)?.insert(key.as_toml_key(), item);
        }
        ConfigMutation::InheritSetting { key } => {
            if let Some(settings) = document.get_mut("settings") {
                if let Some(table) = settings.as_table_mut() {
                    table.remove(key.as_toml_key());
                } else if let Some(table) =
                    settings.as_value_mut().and_then(Value::as_inline_table_mut)
                {
                    table.remove(key.as_toml_key());
                } else {
                    return Err(ConfigError::FormatPreservingEdit);
                }
            }
        }
        _ => return Err(ConfigError::FormatPreservingEdit),
    }
    Ok(())
}

fn parse_document(source: &str) -> Result<DocumentMut, ConfigError> {
    source
        .parse::<DocumentMut>()
        .map_err(|_| ConfigError::FormatPreservingEdit)
}

fn parse_config_unvalidated(source: &str) -> Result<Config, ConfigError> {
    toml::from_str(source).map_err(ConfigError::from)
}

fn validate_mutated_document(document: DocumentMut) -> Result<(String, Config), ConfigError> {
    let rendered = document.to_string();
    let config = Config::parse(&rendered)?;
    Ok((rendered, config))
}

fn render_preserving_source_unvalidated(
    updated: &Config,
    expected_source: &str,
) -> Result<DocumentMut, ConfigError> {
    let original = parse_config_unvalidated(expected_source)?;
    let mut document = expected_source
        .parse::<DocumentMut>()
        .map_err(|_| ConfigError::FormatPreservingEdit)?;
    let generated =
        toml_edit::ser::to_document(updated).map_err(|_| ConfigError::FormatPreservingEdit)?;

    if original.expansion != updated.expansion {
        patch_expansions(
            &mut document,
            &original.expansion,
            &updated.expansion,
            generated.get("expansion"),
        )?;
    }
    replace_if_changed(
        &mut document,
        "hotkey",
        original.hotkey != updated.hotkey,
        generated.get("hotkey"),
    );
    replace_if_changed(
        &mut document,
        "organization",
        original.organization != updated.organization,
        generated.get("organization"),
    );

    let original = &original.settings;
    let settings = &updated.settings;
    // The list must name every setting: the exhaustive pattern below stops
    // the build when a new one is added without it, so an edit can never
    // silently drop a changed setting (WX-1230E-07).
    macro_rules! patch_settings {
        ($($field:ident),+ $(,)?) => {
            let Settings { $($field: _),+ } = settings;
            $({
            if original.$field != settings.$field {
                let item = serialize_item(&settings.$field)?;
                settings_table_mut(&mut document)?.insert(stringify!($field), item);
            }
        })+}; }
    patch_settings!(
        max_buffer_chars,
        undo_chord,
        font_scale,
        libei_token_persistence,
        fcitx5_direct_commit,
        template_env,
        allow_clipboard,
        clipboard_mode,
        usage_stats,
        compatibility_mode,
        keystroke_max_chars,
        ibus_commit_max_chars,
        terminal_apps,
        raw_capture_apps,
        raw_capture_fallback_enabled,
        terminal_paste,
        terminal_paste_allow_clipboard_loss,
        terminal_paste_allow_multiline_typing,
        terminal_paste_selection,
        refusal_notifications,
        ibus_terminal_preedit,
        ibus_preedit_without_surrounding,
        disabled_groups,
    );

    Ok(document)
}

fn patch_expansions(
    document: &mut DocumentMut,
    original: &[ExpansionConfig],
    updated: &[ExpansionConfig],
    generated: Option<&Item>,
) -> Result<(), ConfigError> {
    let mut source_tables = HashMap::new();
    if let Some(item) = document.get("expansion") {
        for table in expansion_tables(item)? {
            let id = expansion_table_id(&table).ok_or(ConfigError::FormatPreservingEdit)?;
            source_tables.insert(id, table);
        }
    }

    let original_by_id: HashMap<_, _> = original
        .iter()
        .map(|snippet| (snippet.id.as_str(), snippet))
        .collect();
    let mut generated_by_id = HashMap::new();
    if let Some(item) = generated {
        for table in expansion_tables(item)? {
            let id = expansion_table_id(&table).ok_or(ConfigError::FormatPreservingEdit)?;
            generated_by_id.insert(id, table);
        }
    }

    let mut result = ArrayOfTables::new();
    for snippet in updated {
        let mut table = match source_tables.remove(&snippet.id) {
            Some(mut table) => {
                let Some(original) = original_by_id.get(snippet.id.as_str()).copied() else {
                    return Err(ConfigError::FormatPreservingEdit);
                };
                let generated = generated_by_id
                    .get(&snippet.id)
                    .ok_or(ConfigError::FormatPreservingEdit)?;
                patch_expansion_table(&mut table, original, snippet, generated)?;
                table
            }
            None => generated_by_id
                .get(&snippet.id)
                .cloned()
                .ok_or(ConfigError::FormatPreservingEdit)?,
        };
        // Keep the ID key's existing spelling and decoration when it is
        // already present; generated tables have it for newly added entries.
        if table.get("id").is_none() {
            let generated_id = generated_by_id
                .get(&snippet.id)
                .and_then(|table| table.get("id"))
                .cloned()
                .ok_or(ConfigError::FormatPreservingEdit)?;
            table.insert("id", generated_id);
        }
        result.push(table);
    }
    document["expansion"] = Item::ArrayOfTables(result);
    Ok(())
}

/// Normalize both `[[expansion]]` tables and `expansion = [{...}]` inline
/// tables for ID-based edits. Existing values are patched before the editor
/// emits the normalized collection in the requested order.
fn expansion_tables(item: &Item) -> Result<Vec<Table>, ConfigError> {
    if let Some(tables) = item.as_array_of_tables() {
        return Ok(tables.iter().cloned().collect());
    }
    let Some(array) = item.as_value().and_then(Value::as_array) else {
        return Err(ConfigError::FormatPreservingEdit);
    };
    array
        .iter()
        .map(|value| match value {
            Value::InlineTable(table) => Ok(table.clone().into_table()),
            _ => Err(ConfigError::FormatPreservingEdit),
        })
        .collect()
}

fn expansion_table_id(table: &Table) -> Option<String> {
    table.get("id")?.as_value()?.as_str().map(str::to_owned)
}

fn patch_expansion_table(
    table: &mut Table,
    original: &ExpansionConfig,
    updated: &ExpansionConfig,
    generated: &Table,
) -> Result<(), ConfigError> {
    macro_rules! patch_fields {
        ($($field:ident),+ $(,)?) => {$({
            if original.$field != updated.$field {
                patch_table_field(table, generated, stringify!($field))?;
            }
        })+};
    }
    // Naming every field here makes a new one a compile error until it is
    // added to the patch list below.
    let ExpansionConfig {
        id: _,
        trigger: _,
        aliases: _,
        replacement: _,
        html: _,
        delivery: _,
        description: _,
        tags: _,
        category: _,
        group: _,
        app_filter: _,
        match_mode: _,
        command: _,
        enabled: _,
        propagate_case: _,
        output_file: _,
    } = updated;
    patch_fields!(
        id,
        trigger,
        aliases,
        replacement,
        html,
        delivery,
        description,
        tags,
        category,
        group,
        app_filter,
        match_mode,
        command,
        enabled,
        propagate_case,
        output_file,
    );
    Ok(())
}

fn patch_table_field(table: &mut Table, generated: &Table, field: &str) -> Result<(), ConfigError> {
    let Some(mut replacement) = generated.get(field).cloned() else {
        table.remove(field);
        return Ok(());
    };
    if let Some(existing) = table.get(field) {
        copy_item_decor(existing, &mut replacement);
        let existing = table
            .get_mut(field)
            .ok_or(ConfigError::FormatPreservingEdit)?;
        *existing = replacement;
    } else {
        table.insert(field, replacement);
    }
    Ok(())
}

fn copy_item_decor(existing: &Item, replacement: &mut Item) {
    match (existing, replacement) {
        (Item::Value(existing), Item::Value(replacement)) => {
            replacement.decor_mut().clone_from(existing.decor());
        }
        (Item::Table(existing), Item::Table(replacement)) => {
            replacement.decor_mut().clone_from(existing.decor());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST_ID: &str = "00000000-0000-4000-8000-000000000001";
    const SECOND_ID: &str = "00000000-0000-4000-8000-000000000002";

    fn edit_expansions(source: &str, updated: &Config) -> Result<String, ConfigError> {
        let original = Config::parse(source)?;
        let mut document = source
            .parse::<DocumentMut>()
            .map_err(|_| ConfigError::FormatPreservingEdit)?;
        let generated =
            toml_edit::ser::to_document(updated).map_err(|_| ConfigError::FormatPreservingEdit)?;
        patch_expansions(
            &mut document,
            &original.expansion,
            &updated.expansion,
            generated.get("expansion"),
        )?;
        let rendered = document.to_string();
        if Config::parse(&rendered)? != *updated {
            return Err(ConfigError::FormatPreservingEdit);
        }
        Ok(rendered)
    }

    #[test]
    fn semantic_round_trip_rejects_a_dropped_setting_update() {
        let rendered = Config::parse("").unwrap();
        let mut updated = rendered.clone();
        updated.settings.allow_clipboard = true;

        let reparsed = Config::parse(&toml::to_string(&rendered).unwrap()).unwrap();
        assert_ne!(reparsed, updated);
    }

    #[test]
    fn deleting_the_last_inline_snippet_keeps_an_empty_valid_collection() {
        let source = format!(
            "expansion = [{{ id = \"{FIRST_ID}\", trigger = \";hi\", replacement = \"Hello\" }}]\n"
        );
        let mut updated = Config::parse(&source).unwrap();
        updated.expansion.clear();

        let rendered = edit_expansions(&source, &updated).unwrap();
        assert!(Config::parse(&rendered).unwrap().expansion.is_empty());
    }

    #[test]
    fn adding_the_first_snippet_to_an_empty_config_works() {
        let source = "# no snippets yet\n";
        let updated = Config::parse(&format!(
            "expansion = [{{ id = \"{FIRST_ID}\", trigger = \";hi\", replacement = \"Hello\" }}]\n"
        ))
        .unwrap();

        let rendered = edit_expansions(source, &updated).unwrap();
        assert_eq!(
            Config::parse(&rendered).unwrap().expansion,
            updated.expansion
        );
    }

    #[test]
    fn reordering_inline_snippets_preserves_the_requested_order() {
        let source = format!(
            "expansion = [\n  {{ id = \"{FIRST_ID}\", trigger = \";hi\", replacement = \"Hello\" }},\n  {{ id = \"{SECOND_ID}\", trigger = \";bye\", replacement = \"Goodbye\" }}\n]\n"
        );
        let mut updated = Config::parse(&source).unwrap();
        updated.expansion.reverse();

        let rendered = edit_expansions(&source, &updated).unwrap();
        assert_eq!(
            Config::parse(&rendered).unwrap().expansion,
            updated.expansion
        );
    }

    #[test]
    fn set_default_and_inherit_remain_distinct_source_mutations() {
        let source = "[settings]\nallow_clipboard = true\n";
        let (set_default, set_default_config) = render_mutation(
            source,
            ConfigMutation::SetSetting {
                key: SettingKey::CompatibilityMode,
                value: toml::Value::String("off".into()),
            },
        )
        .unwrap();
        assert!(set_default.contains("compatibility_mode = \"off\""));
        assert_eq!(
            set_default_config.settings.compatibility_mode,
            CompatibilityMode::Off
        );
        assert_eq!(Config::parse(&set_default).unwrap(), set_default_config);

        let (inherited, inherited_config) = render_mutation(
            &set_default,
            ConfigMutation::InheritSetting {
                key: SettingKey::CompatibilityMode,
            },
        )
        .unwrap();
        assert!(!inherited.contains("compatibility_mode"));
        assert_eq!(
            inherited_config.settings.compatibility_mode,
            CompatibilityMode::Off
        );
    }

    #[test]
    fn mixed_batch_validates_only_the_final_state_in_either_order() {
        let source = "[settings]\nallow_clipboard = false\n";
        let snippet = Config::parse(
            "[settings]\nallow_clipboard = true\n[[expansion]]\nid = \"00000000-0000-4000-8000-000000000001\"\ntrigger = \";clip\"\nreplacement = \"{{clipboard}}\"\n",
        )
        .unwrap()
        .expansion
        .into_iter()
        .next()
        .unwrap();
        let enable_clipboard = ConfigMutation::SetSetting {
            key: SettingKey::AllowClipboard,
            value: toml::Value::Boolean(true),
        };

        let (_snippet_first, first) = render_mutation(
            source,
            ConfigMutation::Batch(vec![
                ConfigMutation::AddSnippet(snippet.clone()),
                enable_clipboard.clone(),
            ]),
        )
        .unwrap();
        let (_setting_first, second) = render_mutation(
            source,
            ConfigMutation::Batch(vec![enable_clipboard, ConfigMutation::AddSnippet(snippet)]),
        )
        .unwrap();

        assert!(first.settings.allow_clipboard);
        assert_eq!(first, second);
    }

    #[test]
    fn update_snippet_mutation_keeps_unrelated_source_comments() {
        let source = format!(
            "# operational note stays attached to the library\n[[expansion]]\nid = \"{FIRST_ID}\"\ntrigger = \";hi\"\nreplacement = \"Hello\"\n\n# second entry stays intact\n[[expansion]]\nid = \"{SECOND_ID}\"\ntrigger = \";bye\"\nreplacement = \"Goodbye\"\n"
        );
        let mut config = Config::parse(&source).unwrap();
        let mut updated = config.expansion[0].clone();
        updated.description = "Greeting".into();
        config.expansion[0] = updated.clone();

        let (rendered, parsed) =
            render_mutation(&source, ConfigMutation::UpdateSnippet(updated)).unwrap();
        assert!(rendered.contains("# operational note stays attached to the library"));
        assert!(rendered.contains("# second entry stays intact"));
        assert_eq!(parsed.expansion, config.expansion);
    }

    #[test]
    fn id_assignment_mutation_only_inserts_ids_into_legacy_source() {
        let source = "[settings]\ncompatibility_mode = \"off\"\n\n# keep this note\n[[expansion]]\ntrigger = \";hello\"\nreplacement = \"Hello\"\n";
        let (rendered, config) = render_mutation(source, ConfigMutation::AssignMissingIds).unwrap();
        assert!(rendered.contains("compatibility_mode = \"off\""));
        assert!(rendered.contains("# keep this note"));
        assert!(config.expansion[0].id.len() == 36);
    }
}

fn settings_table_mut(document: &mut DocumentMut) -> Result<&mut Table, ConfigError> {
    let item = document
        .entry("settings")
        .or_insert_with(|| Item::Table(Table::new()));
    if matches!(item, Item::Value(Value::InlineTable(_))) {
        let inline = std::mem::replace(item, Item::None);
        let Item::Value(Value::InlineTable(inline)) = inline else {
            unreachable!("inline settings table changed during normalization")
        };
        *item = Item::Table(inline.into_table());
    }
    item.as_table_mut().ok_or(ConfigError::FormatPreservingEdit)
}

fn replace_if_changed(
    document: &mut DocumentMut,
    key: &str,
    changed: bool,
    replacement: Option<&Item>,
) {
    if !changed {
        return;
    }
    match replacement {
        Some(item) => document[key] = item.clone(),
        None => {
            document.remove(key);
        }
    }
}

#[derive(Serialize)]
struct ItemWrapper<'a, T> {
    value: &'a T,
}

fn serialize_item<T: Serialize>(value: &T) -> Result<Item, ConfigError> {
    let document = toml_edit::ser::to_document(&ItemWrapper { value })
        .map_err(|_| ConfigError::FormatPreservingEdit)?;
    Ok(document["value"].clone())
}
