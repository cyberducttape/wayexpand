//! Merge imported expansions into a library after exercising their triggers
//! and rendering paths through the same core matcher used by the daemon.

use std::path::Path;

use anyhow::{bail, Context, Result};
use wayexpand_core::{
    merge_imported_expansions_beside_layers, Config, ExpansionConfig, ExpansionEngine, InputEvent,
};

#[derive(Debug, Default)]
pub(crate) struct ImportAddReport {
    pub(crate) added: usize,
    pub(crate) identical_duplicates: usize,
    pub(crate) conflicts_kept: usize,
    pub(crate) expansions_tested: usize,
    pub(crate) trigger_checks: usize,
    pub(crate) form_checks: usize,
    pub(crate) command_checks_not_executed: usize,
    pub(crate) app_filters_not_exercised: usize,
    pub(crate) backup_path: Option<String>,
    pub(crate) daemon_reload_confirmed: Option<bool>,
}

/// Add imported expansions to `path`, preserving existing settings and
/// expansions. Every changed expansion is validated and smoke-tested before
/// an atomic, revision-checked write; the old file is backed up first.
pub(crate) fn add_to_library(path: &Path, imported: &Config) -> Result<ImportAddReport> {
    let current =
        Config::load_versioned(path).map_err(|error| crate::config_load_error(path, error))?;
    let layer_expansions = other_layer_expansions(path, &current);
    add_to_library_with_layers(path, imported, current, layer_expansions)
}

/// [`add_to_library`] with the snippets of the library's other layers given.
fn add_to_library_with_layers(
    path: &Path,
    imported: &Config,
    current: wayexpand_core::LoadedConfig,
    layer_expansions: Vec<ExpansionConfig>,
) -> Result<ImportAddReport> {
    // The daemon loads the default library together with every layer
    // (`snippets.d`, organization snippets, installed packs), and a trigger
    // defined twice across them stops it loading. Treat other layers'
    // snippets as existing ones, so a clashing import is skipped like any
    // other conflict instead of breaking the next daemon start.
    // The same merge as the GUI's import screen.
    let (merged, stats, added_expansions) =
        merge_imported_expansions_beside_layers(&current.config, &layer_expansions, imported);
    // Check the result beside the other layers. A layer entry that
    // overrides a primary snippet by ID takes that snippet's slot, so it is
    // not added a second time; it only reserved its trigger for the merge.
    let merged_ids: std::collections::HashSet<&str> = merged
        .expansion
        .iter()
        .map(|expansion| expansion.id.as_str())
        .collect();
    let mut checked = merged.clone();
    checked.expansion.extend(
        layer_expansions
            .iter()
            .filter(|expansion| !merged_ids.contains(expansion.id.as_str()))
            .cloned(),
    );
    checked.validate().map_err(|error| {
        crate::config_error(format!(
            "merged import failed configuration validation: {}",
            error.safe_summary()
        ))
    })?;

    let smoke = smoke_test_imported(&checked, &added_expansions)?;
    let mut report = ImportAddReport {
        added: stats.added,
        identical_duplicates: stats.identical_duplicates,
        conflicts_kept: stats.conflicts_kept,
        expansions_tested: smoke.expansions_tested,
        trigger_checks: smoke.trigger_checks,
        form_checks: smoke.form_checks,
        command_checks_not_executed: smoke.command_checks_not_executed,
        app_filters_not_exercised: smoke.app_filters_not_exercised,
        backup_path: None,
        daemon_reload_confirmed: None,
    };

    if stats.added == 0 {
        return Ok(report);
    }

    // Validate and test before creating a backup or changing the live config.
    let backup = crate::backup::default_backup_destination(path);
    crate::backup::create_backup(path, &backup)
        .with_context(|| format!("could not back up destination library {}", path.display()))?;
    Config::apply_mutation_if_revision_matches(
        path,
        &current.revision,
        wayexpand_core::ConfigMutation::ReplaceConfig(merged),
    )
    .with_context(|| {
        format!(
            "destination library changed during import; the previous file is backed up at {}",
            backup.display()
        )
    })?;
    report.backup_path = Some(backup.display().to_string());
    if same_path(path, &wayexpand_core::default_config_path()) {
        report.daemon_reload_confirmed = Some(
            wayexpand_core::DaemonClient::from_environment()
                .and_then(|client| client.execute(wayexpand_core::DaemonOperation::Reload))
                .is_ok(),
        );
    }
    Ok(report)
}

/// Snippets the daemon loads from layers other than the base file, from
/// the shared [`wayexpand_core::EffectiveLibrary`] loader (the daemon's rule
/// for when layers apply). They let a clashing import be skipped as a
/// conflict. This is only a pre-filter: the save itself is refused if the
/// served library would fail to load with the result (see
/// `Config::apply_mutation_if_revision_matches`), so an empty list here when
/// the layers do not load now never lets a breaking import through.
fn other_layer_expansions(
    path: &Path,
    current: &wayexpand_core::LoadedConfig,
) -> Vec<ExpansionConfig> {
    let Ok(policy) = crate::doctor::policy::load_policy() else {
        return Vec::new();
    };
    let Ok(library) = wayexpand_core::EffectiveLibrary::with_primary_revision(
        path,
        &policy,
        current.config.clone(),
        &current.revision,
    ) else {
        return Vec::new();
    };
    library.layer_expansions(&current.config)
}

fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || std::fs::canonicalize(left)
            .ok()
            .zip(std::fs::canonicalize(right).ok())
            .is_some_and(|(left, right)| left == right)
}

#[derive(Debug, Default)]
struct SmokeTestStats {
    expansions_tested: usize,
    trigger_checks: usize,
    form_checks: usize,
    command_checks_not_executed: usize,
    app_filters_not_exercised: usize,
}

fn smoke_test_imported(merged: &Config, imported: &[ExpansionConfig]) -> Result<SmokeTestStats> {
    let imported_ids = imported
        .iter()
        .map(|expansion| expansion.id.as_str())
        .collect::<std::collections::HashSet<_>>();
    let mut smoke_config = merged.clone();
    let mut app_filters_not_exercised = 0;
    for expansion in &mut smoke_config.expansion {
        // The core engine can dispatch command-backed expansions. Remove
        // commands from this throwaway copy so no existing or imported
        // command can run during verification; persisted config is untouched.
        expansion.command = None;
        if imported_ids.contains(expansion.id.as_str()) {
            if !expansion.app_filter.is_empty() {
                app_filters_not_exercised += 1;
                // A generic CLI process has no focused-window identity. Test
                // matching and rendering independently; the imported filter
                // itself remains validated and unchanged in `merged`.
                expansion.app_filter.clear();
            }
            // Disabled imports are tested in an enabled smoke-test copy so
            // we verify their trigger and renderer without changing the
            // disabled state that will be saved to the library.
            expansion.enabled = true;
        }
    }
    smoke_config.organization = Default::default();
    smoke_config.validate().map_err(|error| {
        crate::config_error(format!(
            "import smoke-test config is invalid: {}",
            error.safe_summary()
        ))
    })?;
    let mut engine = ExpansionEngine::new(smoke_config).map_err(|error| {
        crate::config_error(format!(
            "could not initialize imported expansions for smoke tests: {}",
            error.safe_summary()
        ))
    })?;
    let mut stats = SmokeTestStats {
        app_filters_not_exercised,
        ..SmokeTestStats::default()
    };

    for expansion in imported {
        for trigger in expansion.effective_triggers() {
            let mut results = engine.process(InputEvent::Text(trigger.clone()));
            results.extend(engine.process(InputEvent::EndOfInput));
            let matched = results
                .iter()
                .find(|result| result.snippet_id.as_ref() == expansion.id);
            if matched.is_none() {
                let is_form = wayexpand_core::form_fields(&expansion.replacement)
                    .is_ok_and(|fields| !fields.is_empty());
                let explanation = engine.explain(&trigger, "import-smoke-test");
                let recognized_form = is_form
                    && explanation.snippet.as_deref() == Some(expansion.trigger.as_str())
                    && explanation.checks.iter().any(|check| {
                        check.name == "trigger" && check.status == wayexpand_core::CheckStatus::Pass
                    });
                if recognized_form {
                    stats.form_checks += 1;
                } else {
                    engine.process(InputEvent::Reset);
                    bail!(
                        "import smoke test failed for expansion {}: its trigger did not produce a match",
                        expansion.id
                    );
                }
            } else if expansion.command.is_some() {
                // Its trigger and static text were exercised, but the
                // original command was removed from the smoke-test copy.
                stats.command_checks_not_executed += 1;
            }
            stats.trigger_checks += 1;
            engine.process(InputEvent::Reset);
        }
        stats.expansions_tested += 1;
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    use wayexpand_core::merge_imported_expansions as merge_imported;
    use wayexpand_core::ImportMergeStats as MergeStats;

    fn config(text: &str) -> Config {
        Config::parse(text).unwrap()
    }

    #[test]
    fn merge_preserves_existing_config_and_skips_conflicts() {
        let current = config(
            "[[expansion]]\ntrigger=';existing'\nreplacement='keep'\n\n[[expansion]]\ntrigger=';conflict'\nreplacement='old'\n\n[[expansion]]\ntrigger=';identical'\nreplacement='same'\n",
        );
        let imported = config(
            "[[expansion]]\ntrigger=';new'\nreplacement='new text'\n\n[[expansion]]\ntrigger=';conflict'\nreplacement='new text'\n\n[[expansion]]\ntrigger=';identical'\nreplacement='same'\n",
        );
        let (merged, stats, added) = merge_imported(&current, &imported);
        assert_eq!(stats.added, 1);
        assert_eq!(stats.conflicts_kept, 1);
        assert_eq!(stats.identical_duplicates, 1);
        assert_eq!(merged.expansion.len(), 4);
        assert_eq!(merged.expansion[1].replacement, "old");
        assert_eq!(added.len(), 1);
        merged.validate().unwrap();
    }

    /// An imported snippet that includes a trigger whose import was skipped
    /// as a conflict would expand the library's text instead of the imported
    /// text, so it is skipped too, along with anything that includes it.
    #[test]
    fn snippets_including_a_conflicting_trigger_are_skipped_too() {
        let current = config("[[expansion]]\ntrigger=';addr'\nreplacement='old address'\n");
        let imported = config(
            "[[expansion]]\ntrigger=';addr'\nreplacement='new address'\n\n\
             [[expansion]]\ntrigger=';sig'\nreplacement='Regards, {{snippet:;addr}}'\n\n\
             [[expansion]]\ntrigger=';card'\nreplacement='{{snippet:;sig}} (card)'\n\n\
             [[expansion]]\ntrigger=';ok'\nreplacement='fine'\n",
        );

        let (merged, stats, added) = merge_imported(&current, &imported);

        let triggers: Vec<&str> = merged
            .expansion
            .iter()
            .map(|expansion| expansion.trigger.as_str())
            .collect();
        assert_eq!(triggers, [";addr", ";ok"]);
        assert_eq!(merged.expansion[0].replacement, "old address");
        assert_eq!(added.len(), 1);
        assert_eq!(
            stats,
            MergeStats {
                added: 1,
                identical_duplicates: 0,
                conflicts_kept: 3,
            }
        );
        merged.validate().unwrap();
    }

    #[test]
    fn smoke_tests_primary_triggers_aliases_and_templates_without_running_commands() {
        let marker = std::env::temp_dir().join(format!(
            "wayexpand-import-command-marker-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(!marker.exists());
        let imported = config(
            &format!("[[expansion]]\ntrigger=';hello'\naliases=[';hi']\nreplacement='Hello {{{{cursor}}}}'\n\n[[expansion]]\ntrigger=';cmd'\nreplacement='safe text'\ncommand={{program='/usr/bin/touch',args=['{}']}}\n", marker.display()),
        );
        let empty = config("");
        let (merged, _, added) = merge_imported(&empty, &imported);
        let report = smoke_test_imported(&merged, &added).unwrap();
        assert_eq!(report.trigger_checks, 3);
        assert_eq!(report.expansions_tested, 2);
        assert_eq!(report.command_checks_not_executed, 1);
        assert_eq!(report.form_checks, 0);
        assert!(
            !marker.exists(),
            "smoke testing executed an imported command"
        );
    }

    #[test]
    fn smoke_test_reports_forms_as_recognized_without_collecting_values() {
        let imported =
            config("[[expansion]]\ntrigger=';form'\nreplacement='Hello {{field:name}}'\n");
        let empty = config("");
        let (merged, _, added) = merge_imported(&empty, &imported);
        let report = smoke_test_imported(&merged, &added).unwrap();
        assert_eq!(report.form_checks, 1);
        assert_eq!(report.trigger_checks, 1);
        assert_eq!(report.expansions_tested, 1);
    }

    /// A destination library that does not parse is reported by location
    /// only, with the configuration exit code, as other commands report it.
    #[test]
    fn a_broken_destination_library_is_reported_without_quoting_it() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-import-add-broken-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.join("expansions.toml");
        std::fs::write(
            &path,
            "[[expansion]]\ntrigger = ';pw'\nreplacement = \"hunter2-secret\n",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let imported = config("[[expansion]]\ntrigger=';new'\nreplacement='new text'\n");

        let error = crate::normalize_error(add_to_library(&path, &imported).unwrap_err());
        std::fs::remove_dir_all(&root).unwrap();
        let message = format!("{error:#}");
        assert!(!message.contains("hunter2"), "{message}");
        assert_eq!(crate::exit_code_for(&error), crate::EXIT_CONFIG);
    }

    #[test]
    fn add_to_library_tests_then_saves_and_backs_up_atomically() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-import-add-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.join("expansions.toml");
        let current = config("[[expansion]]\ntrigger=';old'\nreplacement='old text'\n");
        Config::save_atomic_text(&path, &toml::to_string_pretty(&current).unwrap()).unwrap();
        let imported = config("[[expansion]]\ntrigger=';new'\nreplacement='new text'\n");

        let report = add_to_library(&path, &imported).unwrap();
        let saved = Config::load(&path).unwrap();
        assert_eq!(report.added, 1);
        assert_eq!(report.trigger_checks, 1);
        assert_eq!(report.expansions_tested, 1);
        assert!(report
            .backup_path
            .as_ref()
            .is_some_and(|backup| Path::new(backup).is_file()));
        assert_eq!(saved.expansion.len(), 2);
        assert!(saved
            .expansion
            .iter()
            .any(|expansion| expansion.trigger == ";old"));
        assert!(saved
            .expansion
            .iter()
            .any(|expansion| expansion.trigger == ";new"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The daemon loads the default library with every other layer, and a
    /// trigger defined twice across them stops it loading. A snippet whose
    /// trigger another layer already uses is skipped as a conflict.
    #[test]
    fn imported_triggers_another_layer_uses_are_skipped() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-import-layers-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.join("expansions.toml");
        let current = config("[[expansion]]\ntrigger=';old'\nreplacement='old text'\n");
        Config::save_atomic_text(&path, &toml::to_string_pretty(&current).unwrap()).unwrap();
        let layer = config("[[expansion]]\ntrigger=';team'\nreplacement='from a pack'\n");
        let imported = config(
            "[[expansion]]\ntrigger=';team'\nreplacement='imported'\n\n[[expansion]]\ntrigger=';new'\nreplacement='new text'\n",
        );

        let loaded = Config::load_versioned(&path).unwrap();
        let report =
            add_to_library_with_layers(&path, &imported, loaded, layer.expansion.clone()).unwrap();
        let saved = Config::load(&path).unwrap();
        std::fs::remove_dir_all(root).unwrap();

        assert_eq!((report.added, report.conflicts_kept), (1, 1));
        let triggers: Vec<_> = saved.expansion.iter().map(|e| e.trigger.as_str()).collect();
        assert_eq!(triggers, [";old", ";new"]);
    }

    /// WX-1229-04: a layer that overrides a primary snippet by stable ID
    /// and changes its trigger reserves the new trigger. An import of that
    /// trigger is skipped as a conflict, unrelated snippets are still
    /// imported, and the override is not added a second time.
    #[test]
    fn an_id_override_that_changes_the_trigger_reserves_it() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-import-override-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.join("expansions.toml");
        let id = "a6211c93-198e-4726-9785-4a82e419c465";
        let current = config(&format!(
            "[[expansion]]\nid='{id}'\ntrigger=';old'\nreplacement='old text'\n"
        ));
        Config::save_atomic_text(&path, &toml::to_string_pretty(&current).unwrap()).unwrap();
        let layer = config(&format!(
            "[[expansion]]\nid='{id}'\ntrigger=';new'\nreplacement='pack text'\n"
        ));
        let imported = config(
            "[[expansion]]\ntrigger=';new'\nreplacement='imported'\n\n\
             [[expansion]]\ntrigger=';other'\nreplacement='other'\n\n\
             [[expansion]]\ntrigger=';uses'\nreplacement='{{snippet:;new}}'\n",
        );

        let loaded = Config::load_versioned(&path).unwrap();
        let report =
            add_to_library_with_layers(&path, &imported, loaded, layer.expansion.clone()).unwrap();
        let saved = Config::load(&path).unwrap();
        std::fs::remove_dir_all(root).unwrap();

        // `;new` conflicts; `;uses` includes the conflicting trigger, so it
        // would expand the pack's text and is left out too.
        assert_eq!((report.added, report.conflicts_kept), (1, 2));
        let triggers: Vec<_> = saved.expansion.iter().map(|e| e.trigger.as_str()).collect();
        assert_eq!(triggers, [";old", ";other"]);
    }
}
