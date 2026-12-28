use std::path::Path;

use anyhow::Result;
use wayexpand_core::{import_espanso, Config, EspansoImportReport};

pub(crate) use wayexpand_core::ImportMergeStats;

/// Merge imported snippets without replacing the user's existing library,
/// with the same rules as `wayexpand import --add`.
/// Replace the library's snippets with the imported ones. Settings, hotkeys
/// and organization policy are kept: an import carries only defaults for
/// those, and "replace the library" promises to replace snippets only.
pub(crate) fn replace_library_with_imported(current: &Config, imported: &Config) -> Config {
    let mut replaced = current.clone();
    replaced.expansion = imported.expansion.clone();
    replaced
}

pub(crate) fn merge_imported_expansions(
    current: &Config,
    imported: &Config,
) -> (Config, ImportMergeStats) {
    let (merged, stats, _added) = wayexpand_core::merge_imported_expansions(current, imported);
    (merged, stats)
}

/// Load and validate an Espanso library for review without mutating the
/// active configuration. The caller decides when to apply the preview.
pub(crate) fn preview_espanso(path: &Path) -> Result<(Config, EspansoImportReport)> {
    let imported = import_espanso(path)?;
    Ok((imported.config, imported.report))
}
