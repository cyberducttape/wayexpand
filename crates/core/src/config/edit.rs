//! Format-preserving mutations of validated configuration snapshots.

use super::*;
use serde::Serialize;
use std::collections::HashMap;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value};

pub(super) fn save_preserving_source(
    updated: &Config,
    path: impl AsRef<Path>,
    expected: &ConfigRevision,
) -> Result<(ConfigRevision, String), ConfigError> {
    let original = Config::parse(&expected.0)?;
    let mut document = expected
        .0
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
    macro_rules! patch_settings {
        ($($field:ident),+ $(,)?) => {$({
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
        terminal_apps,
        raw_capture_apps,
        raw_capture_fallback_enabled,
        terminal_paste,
        refusal_notifications,
    );

    let rendered = document.to_string();
    ensure_semantic_round_trip(&rendered, updated)?;
    let revision = Config::save_text_if_revision_matches(path, &rendered, expected)?;
    Ok((revision, rendered))
}

fn ensure_semantic_round_trip(rendered: &str, updated: &Config) -> Result<(), ConfigError> {
    let reparsed = Config::parse(rendered)?;
    if reparsed != *updated {
        return Err(ConfigError::FormatPreservingEdit);
    }
    Ok(())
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
    patch_fields!(
        id,
        trigger,
        aliases,
        replacement,
        delivery,
        description,
        tags,
        category,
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
        ensure_semantic_round_trip(&rendered, updated)?;
        Ok(rendered)
    }

    #[test]
    fn semantic_round_trip_rejects_a_dropped_setting_update() {
        let rendered = Config::parse("").unwrap();
        let mut updated = rendered.clone();
        updated.settings.allow_clipboard = true;

        assert!(matches!(
            ensure_semantic_round_trip(&toml::to_string(&rendered).unwrap(), &updated),
            Err(ConfigError::FormatPreservingEdit)
        ));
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
