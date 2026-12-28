use std::path::Path;

use anyhow::Result;
use wayexpand_core::{import_espanso, Config, EspansoImportReport};

pub(crate) use wayexpand_core::ImportMergeStats;

/// Merge imported snippets without replacing the user's existing library,
/// with the same rules as `wayexpand import --add`.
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
