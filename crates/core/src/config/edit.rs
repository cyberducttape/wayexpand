//! Format-preserving mutations of validated configuration snapshots.

use super::*;
use serde::Serialize;
use toml_edit::{DocumentMut, Item, Table, Value};

pub(super) fn save_preserving_source(
    updated: &Config,
    path: impl AsRef<Path>,
    expected: &ConfigRevision,
) -> Result<ConfigRevision, ConfigError> {
    let original = Config::parse(&expected.0)?;
    let mut document = expected
        .0
        .parse::<DocumentMut>()
        .map_err(|_| ConfigError::FormatPreservingEdit)?;
    let generated =
        toml_edit::ser::to_document(updated).map_err(|_| ConfigError::FormatPreservingEdit)?;

    replace_if_changed(
        &mut document,
        "expansion",
        original.expansion != updated.expansion,
        generated.get("expansion"),
    );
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

    Config::save_text_if_revision_matches(path, &document.to_string(), expected)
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
