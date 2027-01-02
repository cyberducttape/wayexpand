//! Snippet library and configuration commands: test, preview, list, search, validate, import, packs, enable/mode edits, backup, edit, and fleet.

use super::Args;
use crate::args::take_flag;
use crate::*;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;

pub(crate) fn test_command(mut args: Args) -> Result<()> {
    let trigger = args
        .next()
        .ok_or_else(|| usage_error("usage: wayexpand test <text> [--json] [config]"))?;
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    if rest.len() > 1 {
        usage_bail!("usage: wayexpand test <text> [--json] [config]");
    }
    let path = rest
        .into_iter()
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    let config = crate::errors::load_effective_config(&path)?;
    let form_triggers: Vec<(String, bool)> = config
        .expansion
        .iter()
        .filter(|expansion| {
            wayexpand_core::form_fields(&expansion.replacement)
                .is_ok_and(|fields| !fields.is_empty())
        })
        .map(|expansion| (expansion.trigger.clone(), expansion.is_keyboard_matchable()))
        .collect();
    let mut engine = ExpansionEngine::new(config).map_err(|error| {
        config_error(format!("configuration invalid: {}", error.safe_summary()))
    })?;
    let mut results = engine.process(InputEvent::Text(trigger.clone()));
    results.extend(engine.process(InputEvent::EndOfInput));
    if requested_json {
        let form = results
            .is_empty()
            .then(|| engine.explain(&trigger, "unknown"));
        let form = form.as_ref().and_then(|explanation| {
            let snippet = explanation.snippet.as_ref()?;
            form_triggers
                .iter()
                .find(|(candidate, _)| candidate == snippet)
                .map(|(trigger, enabled)| (explanation, trigger, enabled))
        });
        let response = if let Some((explanation, form_trigger, enabled)) = form {
            serde_json::json!({
                "matched": false,
                "trigger_recognized": true,
                "trigger": form_trigger,
                "form": true,
                "enabled": enabled,
                "reason": if !enabled {
                    "snippet is disabled"
                } else if explanation.checks.iter().any(|check| {
                    check.name == "app filter" && check.status == wayexpand_core::CheckStatus::Fail
                }) {
                    "snippet is blocked by its application filter"
                } else {
                    "interactive form fields are collected by the running GUI; the CLI simulation cannot collect them"
                },
                "results": [],
            })
        } else {
            serde_json::json!({
                "matched": !results.is_empty(),
                "results": results.iter().map(|result| serde_json::json!({
                    "trigger_characters": result.trigger.graphemes(true).count(),
                    "erase_characters": result.matched_text.graphemes(true).count(),
                    "replacement_bytes": result.insert.len(),
                    "replacement": result.insert.as_str(),
                    "cursor_offset": result.cursor_offset,
                })).collect::<Vec<_>>(),
            })
        };
        println!("{response}");
    } else {
        match results.last() {
            Some(result) => println!("{}", result.insert.as_str()),
            None => {
                let explanation = engine.explain(&trigger, "unknown");
                let form = explanation.snippet.as_ref().and_then(|snippet| {
                    form_triggers
                        .iter()
                        .find(|(candidate, _)| candidate == snippet)
                });
                if let Some((form_trigger, enabled)) = form {
                    if !enabled {
                        println!("snippet {form_trigger} is disabled");
                    } else if explanation.checks.iter().any(|check| {
                        check.name == "app filter"
                            && check.status == wayexpand_core::CheckStatus::Fail
                    }) {
                        println!("snippet {form_trigger} is blocked by its application filter");
                    } else {
                        println!("snippet {form_trigger} opens an interactive form; use the running GUI to collect its fields");
                    }
                } else {
                    println!("no expansion matched");
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn test_hotkey_command(mut args: Args) -> Result<()> {
    let chord_text = args
        .next()
        .ok_or_else(|| usage_error("usage: wayexpand test-hotkey <chord> [--json] [config]"))?;
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    if rest.len() > 1 {
        usage_bail!("usage: wayexpand test-hotkey <chord> [--json] [config]");
    }
    let path = rest
        .into_iter()
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    let chord = wayexpand_core::KeyChord::parse(&chord_text)
        .map_err(|error| config_error(format!("invalid hotkey chord: {error}")))?;
    let config = crate::errors::load_effective_config(&path)?;
    let engine = ExpansionEngine::new(config).map_err(|error| {
        config_error(format!("configuration invalid: {}", error.safe_summary()))
    })?;
    let actions = engine.process_key(&chord);
    if requested_json {
        println!(
            "{}",
            serde_json::json!({
                "chord": chord.to_string(),
                "matched": !actions.is_empty(),
                "actions": actions.iter().map(|action| serde_json::json!({
                    "description": action.description,
                    "program": action.command.program,
                    "args": action.command.args,
                })).collect::<Vec<_>>(),
            })
        );
    } else if actions.is_empty() {
        println!("no hotkey matched {}", chord);
    } else {
        for action in actions {
            println!("{} → {}", chord, action.description);
        }
    }
    Ok(())
}

pub(crate) fn preview_command(mut args: Args) -> Result<()> {
    let trigger = args.next().ok_or_else(|| {
            usage_error("usage: wayexpand preview <trigger> [--preview-app APP|--preview-app=APP] [--json] [config]")
        })?;
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    let preview_app = take_option(&mut rest, "--preview-app")?;
    if rest.len() > 1 {
        usage_bail!("usage: wayexpand preview <trigger> [--preview-app APP|--preview-app=APP] [--json] [config]");
    }
    let path = rest
        .into_iter()
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    let config = crate::errors::load_effective_config(&path)?;
    let form_triggers: Vec<(String, bool)> = config
        .expansion
        .iter()
        .filter(|expansion| {
            wayexpand_core::form_fields(&expansion.replacement)
                .is_ok_and(|fields| !fields.is_empty())
        })
        .map(|expansion| (expansion.trigger.clone(), expansion.is_keyboard_matchable()))
        .collect();
    let mut engine = ExpansionEngine::new(config).map_err(|error| {
        config_error(format!("configuration invalid: {}", error.safe_summary()))
    })?;
    if let Some(app_id) = preview_app.as_deref() {
        engine.set_current_window(Some(wayexpand_core::WindowContext {
            app_id: Some(app_id.to_owned()),
            title: None,
            instance_id: None,
        }));
    }
    let mut results = engine.process(InputEvent::Text(trigger.clone()));
    results.extend(engine.process(InputEvent::EndOfInput));
    match results.last() {
        Some(result) => {
            if requested_json {
                println!(
                    "{}",
                    serde_json::json!({
                        "matched": true,
                        "trigger": result.trigger.as_ref(),
                        "replacement": result.insert.as_str(),
                        "cursor_offset": result.cursor_offset,
                    })
                );
            } else {
                println!("trigger: {}", result.trigger);
                println!("replacement:");
                println!("{}", result.insert.as_str());
            }
        }
        None => {
            let explanation = engine.explain(&trigger, "unknown");
            let form = explanation
                .snippet
                .as_ref()
                .and_then(|snippet| form_triggers.iter().find(|(trigger, _)| trigger == snippet));
            if let Some((form_trigger, enabled)) = form {
                let state = form_preview_state(&explanation, *enabled, preview_app.is_some());
                if requested_json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "matched": state.matched,
                            "trigger_recognized": true,
                            "trigger": form_trigger,
                            "form": true,
                            "previewable": false,
                            "reason": state.reason,
                        })
                    );
                } else if state.matched {
                    println!("trigger: {form_trigger}");
                    println!(
                        "this snippet opens an interactive form and cannot be rendered by preview"
                    );
                    println!("forms require a verified replacement route; the active route may refuse them safely");
                } else if state.app_filter_blocked {
                    println!("snippet {form_trigger} is not enabled for this application");
                } else {
                    println!("snippet {form_trigger} is disabled");
                }
            } else if requested_json {
                println!("{}", serde_json::json!({"matched": false}));
            } else {
                println!("no expansion matched");
            }
        }
    }
    Ok(())
}

struct FormPreviewState {
    matched: bool,
    app_filter_blocked: bool,
    reason: &'static str,
}

fn form_preview_state(
    explanation: &wayexpand_core::Explanation,
    enabled: bool,
    preview_app_supplied: bool,
) -> FormPreviewState {
    let app_filter_blocked = explanation.checks.iter().any(|check| {
        check.name == "app filter" && check.status == wayexpand_core::CheckStatus::Fail
    });
    let matched = enabled && !app_filter_blocked;
    let reason = if !enabled {
        "snippet is disabled"
    } else if app_filter_blocked && preview_app_supplied {
        "preview application does not satisfy this snippet's app filter"
    } else if app_filter_blocked {
        "snippet has an app filter; pass --preview-app APP to check it"
    } else {
        "interactive forms require a verified replacement route and cannot be rendered by this preview"
    };
    FormPreviewState {
        matched,
        app_filter_blocked,
        reason,
    }
}

#[cfg(test)]
mod preview_form_tests {
    use super::*;

    fn explanation(app_id: Option<&str>) -> wayexpand_core::Explanation {
        let config = Config::parse(
            "[[expansion]]\ntrigger = '.form'\nreplacement = '{{field:summary|required}}'\napp_filter = ['org.example.allowed']\n",
        )
        .unwrap();
        let mut engine = ExpansionEngine::new(config).unwrap();
        if let Some(app_id) = app_id {
            engine.set_current_window(Some(wayexpand_core::WindowContext {
                app_id: Some(app_id.to_owned()),
                title: None,
                instance_id: None,
            }));
        }
        engine.explain(".form", "unknown")
    }

    #[test]
    fn form_preview_respects_the_requested_application_filter() {
        let allowed = form_preview_state(&explanation(Some("org.example.allowed")), true, true);
        assert!(allowed.matched);
        assert!(!allowed.app_filter_blocked);
        assert!(allowed.reason.contains("verified replacement route"));

        let denied = form_preview_state(&explanation(Some("org.example.denied")), true, true);
        assert!(!denied.matched);
        assert!(denied.app_filter_blocked);
        assert!(denied.reason.contains("does not satisfy"));
    }

    #[test]
    fn form_preview_requires_an_application_to_check_a_filter() {
        let state = form_preview_state(&explanation(None), true, false);
        assert!(!state.matched);
        assert!(state.app_filter_blocked);
        assert!(state.reason.contains("pass --preview-app APP"));
    }

    #[test]
    fn disabled_form_remains_unmatched_even_for_an_allowed_application() {
        let state = form_preview_state(&explanation(Some("org.example.allowed")), false, true);
        assert!(!state.matched);
        assert!(!state.app_filter_blocked);
        assert_eq!(state.reason, "snippet is disabled");
    }
}

/// One human-readable library line: state, trigger, aliases, description.
fn expansion_line(expansion: &wayexpand_core::ExpansionConfig) -> String {
    let mut line = format!(
        "{} {}",
        if expansion.enabled { "[on ]" } else { "[off]" },
        expansion.trigger
    );
    if !expansion.aliases.is_empty() {
        line.push_str(&format!(" (also {})", expansion.aliases.join(", ")));
    }
    if !expansion.description.is_empty() {
        line.push_str(&format!(" — {}", expansion.description));
    }
    line
}

pub(crate) fn list_command(args: Args) -> Result<()> {
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    if rest.len() > 1 {
        usage_bail!("usage: wayexpand list [--json] [config]");
    }
    let path = rest
        .into_iter()
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    // Inspection: never migrates or rewrites the library (WX-1229-03).
    let config = Config::load_read_only(&path)
        .map(|loaded| loaded.config)
        .map_err(|error| config_load_error(&path, error))?;
    if requested_json {
        println!(
            "{}",
            serde_json::json!({
                "config": path,
                "count": config.expansion.len(),
                "hotkey_count": config.hotkey.len(),
                "expansions": config.expansion,
                "hotkeys": config.hotkey,
            })
        );
    } else {
        println!(
            "{} expansion(s) in {}",
            config.expansion.len(),
            path.display()
        );
        for expansion in config.expansion {
            println!("{}", expansion_line(&expansion));
        }
    }
    Ok(())
}

pub(crate) fn search_command(mut args: Args) -> Result<()> {
    let query = args
        .next()
        .ok_or_else(|| usage_error("usage: wayexpand search <query> [--json] [config]"))?;
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    if rest.len() > 1 {
        usage_bail!("usage: wayexpand search <query> [--json] [config]");
    }
    let path = rest
        .into_iter()
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    let query_lower = query.to_lowercase();
    let config = Config::load_read_only(&path)
        .map(|loaded| loaded.config)
        .map_err(|error| config_load_error(&path, error))?;
    let matches: Vec<_> = config
        .expansion
        .into_iter()
        .filter(|expansion| {
            format!(
                "{} {} {} {}",
                expansion.trigger,
                expansion.aliases.join(" "),
                expansion.description,
                expansion.tags.join(" ")
            )
            .to_lowercase()
            .contains(&query_lower)
        })
        .collect();
    if requested_json {
        println!(
            "{}",
            serde_json::json!({
                "query": query,
                "config": path,
                "count": matches.len(),
                "expansions": matches,
            })
        );
    } else if matches.is_empty() {
        println!("no expansions matched {query:?}");
    } else {
        for expansion in &matches {
            println!("{}", expansion_line(expansion));
        }
    }
    Ok(())
}

pub(crate) fn validate_command(args: Args) -> Result<()> {
    let mut rest: Vec<String> = args.collect();
    let merged = if let Some(index) = rest.iter().position(|arg| arg == "--fleet") {
        rest.remove(index);
        true
    } else {
        false
    };
    let deny_risks = if let Some(index) = rest.iter().position(|arg| arg == "--deny-risks") {
        rest.remove(index);
        true
    } else {
        false
    };
    let requested_json = take_json_flag(&mut rest);
    if rest.len() > 1 {
        usage_bail!("usage: wayexpand validate [--fleet] [--json] [--deny-risks] [config]");
    }
    let path = rest
        .into_iter()
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    let policy = load_policy()?;
    // Validation is inspection: it never migrates IDs (WX-1229-03).
    let loaded = Config::load_read_only(&path).map_err(|error| config_load_error(&path, error))?;
    let base_source = loaded.source().to_owned();
    let config = loaded.config;
    Config::validate_library_files(&path).map_err(|error| {
        config_error(format!(
            "library configuration invalid: {}",
            error.safe_summary()
        ))
    })?;
    let (config, policy_violations) = if merged {
        let fleet = FleetConfig::load_standard_with_base_source_and_policy(
            config,
            &base_source,
            &policy,
            wayexpand_core::LibraryLoadMode::Inspect,
        )
        .map_err(|error| {
            config_error(format!(
                "fleet configuration invalid: {}",
                error.safe_summary()
            ))
        })?;
        (fleet.config, fleet.policy_violations)
    } else {
        let mut config = config;
        config
            .apply_administrator_policy(&policy)
            .map_err(|error| {
                config_error(format!(
                    "organization policy rejects configuration: {}",
                    error.safe_summary()
                ))
            })?;
        (config, Vec::new())
    };
    for violation in &policy_violations {
        eprintln!("policy warning: {violation}");
    }
    if config.organization.require_absolute_commands && !config.organization.safe_mode {
        let relative_commands = config
            .expansion
            .iter()
            .filter_map(|expansion| expansion.command.as_ref())
            .chain(config.hotkey.iter().map(|hotkey| &hotkey.command))
            .filter(|command| {
                config
                    .organization
                    .command_path_violation(&command.program)
                    .is_some()
            })
            .count();
        if relative_commands > 0 {
            eprintln!(
                    "warning: audit policy found {relative_commands} command(s) with relative program paths; they are allowed in audit mode"
                );
        }
    }
    let risks = wayexpand_core::trigger_risks(&config);
    let notes = wayexpand_core::trigger_notes(&config);
    let hotkey_notes = wayexpand_core::hotkey_notes(&config);
    let command_count = config
        .expansion
        .iter()
        .filter(|expansion| expansion.command.is_some())
        .count()
        + config.hotkey.len();
    if requested_json {
        println!(
            "{}",
            serde_json::json!({
                "valid": true,
                "fleet": merged,
                "expansion_count": config.expansion.len(),
                "hotkey_count": config.hotkey.len(),
                "max_buffer_chars": config.settings.max_buffer_chars,
                "policy_violations": policy_violations,
                "trigger_risks": risks,
                "trigger_notes": notes,
                "hotkey_notes": hotkey_notes,
                "command_count": command_count,
            })
        );
    } else {
        println!(
            "configuration valid{}: {} expansion(s), buffer limit {}",
            if merged { " (fleet merged)" } else { "" },
            config.expansion.len(),
            config.settings.max_buffer_chars
        );
        for risk in &risks {
            println!("trigger risk: {} {}", risk.trigger, risk.reason);
        }
        for note in &notes {
            println!("trigger note: {} {}", note.trigger, note.reason);
        }
        for note in &hotkey_notes {
            println!("hotkey note: {}: {}", note.chord, note.reason);
        }
    }
    if deny_risks && !risks.is_empty() {
        return Err(config_error(format!(
            "{} trigger risk(s) found; rename the triggers or drop --deny-risks",
            risks.len()
        )));
    }
    Ok(())
}

/// Print the stable machine-readable configuration shape used by authoring
/// tools. This is intentionally descriptive; Config remains authoritative for
/// defaults, limits, and unknown-field rejection.
pub(crate) fn schema_command(mut args: Args) -> Result<()> {
    let json_schema = match args.next().as_deref() {
        None => false,
        Some("--json-schema") => true,
        Some(_) => usage_bail!("usage: wayexpand schema [--json-schema]"),
    };
    if args.next().is_some() {
        usage_bail!("usage: wayexpand schema [--json-schema]");
    }
    let schema = super::json_schema::config_schema();
    if json_schema {
        println!("{}", serde_json::to_string_pretty(&schema)?);
        return Ok(());
    }
    // The original summary, with field lists taken from the JSON Schema so
    // both stay in step with the configuration types.
    let fields = |definition| super::json_schema::field_names(&schema, definition);
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "schema_version": 1,
            "format": "toml",
            "json_schema": super::json_schema::SCHEMA_ID,
            "root": {
                "expansion": { "type": "array", "items": "ExpansionConfig" },
                "hotkey": { "type": "array", "items": "HotkeyConfig" },
                "settings": { "type": "Settings" },
                "organization": { "type": "OrganizationPolicy" }
            },
            "types": {
                "ExpansionConfig": {
                    "required": ["trigger", "replacement"],
                    "fields": fields("ExpansionConfig")
                },
                "HotkeyConfig": {
                    "required": ["chord", "command"],
                    "fields": fields("HotkeyConfig")
                },
                "Settings": { "fields": fields("Settings") },
                "CommandConfig": { "fields": fields("CommandConfig") },
                "OrganizationPolicy": { "fields": fields("OrganizationPolicy") }
            }
        }))?
    );
    Ok(())
}

pub(crate) fn import_command(mut args: Args) -> Result<()> {
    const USAGE: &str = "usage: wayexpand import <espanso|autokey> <file-or-directory> [--strict] [--report-json] [--add [--config PATH]]";
    let format = args.next().ok_or_else(|| usage_error(USAGE))?;
    let source = args.next().ok_or_else(|| usage_error(USAGE))?;
    if format != "espanso" && format != "autokey" {
        usage_bail!("{USAGE}");
    }
    let mut strict = false;
    let mut report_json = false;
    let mut add_to_active_library = false;
    let mut destination = None;
    let mut options = args.collect::<Vec<_>>().into_iter();
    while let Some(option) = options.next() {
        match option.as_str() {
            "--strict" => strict = true,
            "--report-json" => report_json = true,
            "--add" | "--merge" => add_to_active_library = true,
            "--config" => {
                let path = options
                    .next()
                    .ok_or_else(|| usage_error("--config requires a destination path"))?;
                destination = Some(PathBuf::from(path));
            }
            _ => usage_bail!("{USAGE}"),
        }
    }
    if destination.is_some() && !add_to_active_library {
        usage_bail!("--config can only be used with --add");
    }
    let destination = destination.unwrap_or_else(default_config_path);
    match format.as_str() {
        "espanso" => {
            let mode = if strict {
                wayexpand_core::EspansoImportMode::Strict
            } else {
                wayexpand_core::EspansoImportMode::Permissive
            };
            let imported = wayexpand_core::import_espanso_with_mode(Path::new(&source), mode)?;
            if add_to_active_library {
                if !report_json {
                    eprintln!(
                        "Espanso migration: {} fully migrated, {} migrated with warnings, {} unsupported",
                        imported.report.fully_migrated,
                        imported.report.migrated_with_warnings,
                        imported.report.unsupported
                    );
                    for warning in &imported.report.warnings {
                        for detail in &warning.details {
                            eprintln!("warning: {}: {detail}", warning.trigger);
                        }
                    }
                    for unsupported in &imported.report.unsupported_matches {
                        eprintln!(
                            "unsupported: {}: {}",
                            unsupported.trigger, unsupported.reason
                        );
                    }
                }
                let report =
                    crate::commands::import_add::add_to_library(&destination, &imported.config)?;
                print_import_add_report(
                    format.as_str(),
                    serde_json::to_value(&imported.report)?,
                    report,
                    report_json,
                    &destination,
                )?;
                return Ok(());
            }
            if report_json {
                eprintln!("{}", serde_json::to_string(&imported.report)?);
            } else {
                eprintln!(
                    "Espanso migration: {} fully migrated, {} migrated with warnings, {} unsupported",
                    imported.report.fully_migrated,
                    imported.report.migrated_with_warnings,
                    imported.report.unsupported
                );
                for warning in &imported.report.warnings {
                    for detail in &warning.details {
                        eprintln!("warning: {}: {detail}", warning.trigger);
                    }
                }
                for unsupported in &imported.report.unsupported_matches {
                    eprintln!(
                        "unsupported: {}: {}",
                        unsupported.trigger, unsupported.reason
                    );
                }
            }
            print!("{}", toml::to_string_pretty(&imported.config)?);
        }
        "autokey" => {
            let mode = if strict {
                wayexpand_core::AutoKeyImportMode::Strict
            } else {
                wayexpand_core::AutoKeyImportMode::Permissive
            };
            let imported = wayexpand_core::import_autokey(Path::new(&source), mode)?;
            if add_to_active_library {
                if !report_json {
                    eprintln!(
                        "AutoKey migration: {} imported, {} skipped, {} need review",
                        imported.report.imported,
                        imported.report.skipped,
                        imported.report.needs_review
                    );
                    for warning in &imported.report.warnings {
                        eprintln!(
                            "skipped: {}: {} (remediation: {})",
                            warning.entry, warning.reason, warning.remediation
                        );
                    }
                }
                let report =
                    crate::commands::import_add::add_to_library(&destination, &imported.config)?;
                print_import_add_report(
                    format.as_str(),
                    serde_json::to_value(&imported.report)?,
                    report,
                    report_json,
                    &destination,
                )?;
                return Ok(());
            }
            if report_json {
                eprintln!("{}", serde_json::to_string(&imported.report)?);
            } else {
                eprintln!(
                    "AutoKey migration: {} imported, {} skipped, {} need review",
                    imported.report.imported, imported.report.skipped, imported.report.needs_review
                );
                for warning in &imported.report.warnings {
                    eprintln!(
                        "skipped: {}: {} (remediation: {})",
                        warning.entry, warning.reason, warning.remediation
                    );
                }
            }
            print!("{}", toml::to_string_pretty(&imported.config)?);
        }
        _ => unreachable!("format validated above"),
    }
    Ok(())
}

fn print_import_add_report(
    format: &str,
    import_report: serde_json::Value,
    report: crate::commands::import_add::ImportAddReport,
    report_json: bool,
    destination: &Path,
) -> Result<()> {
    let saved = report.backup_path.is_some();
    if report_json {
        eprintln!(
            "{}",
            serde_json::json!({
                "format": format,
                "destination": destination.display().to_string(),
                "saved": saved,
                "import": import_report,
                "added": report.added,
                "identical_duplicates": report.identical_duplicates,
                "conflicts_kept": report.conflicts_kept,
                "expansions_tested": report.expansions_tested,
                "trigger_checks": report.trigger_checks,
                "form_checks": report.form_checks,
                "command_checks_not_executed": report.command_checks_not_executed,
                "app_filters_not_exercised": report.app_filters_not_exercised,
                "backup": report.backup_path,
                "daemon_reload_confirmed": report.daemon_reload_confirmed,
            })
        );
    } else {
        eprintln!(
            "Import add: {} added, {} identical duplicates ignored, {} trigger conflicts kept",
            report.added, report.identical_duplicates, report.conflicts_kept
        );
        eprintln!(
            "Smoke tests: {} expansions verified across {} trigger checks, {} forms recognized, {} command-backed expansions matched but not executed, {} app filters not exercised",
            report.expansions_tested,
            report.trigger_checks,
            report.form_checks,
            report.command_checks_not_executed,
            report.app_filters_not_exercised
        );
        if let Some(backup) = report.backup_path {
            eprintln!("Previous library backed up to {backup}");
            eprintln!("Added expansions to {}", destination.display());
            if report.daemon_reload_confirmed == Some(false) {
                eprintln!("warning: the daemon did not confirm reload; run `wayexpand reload` if changes are not active yet");
            }
        } else {
            eprintln!(
                "No library changes were needed at {}",
                destination.display()
            );
        }
    }
    Ok(())
}

/// When policy requires signed packs, its signers file is the
/// organization's trust root: a signers file the user chooses would let any
/// self-signed pack through.
pub(crate) fn pack_signers_override_refusal(
    policy: &wayexpand_core::OrganizationPolicy,
    signers_overridden: bool,
) -> Option<String> {
    (signers_overridden && policy.safe_mode && policy.require_signed_packs).then(|| {
        format!(
            "organization policy requires packs signed by a signer in {}; --signers cannot replace it",
            policy.pack_signers_file
        )
    })
}

pub(crate) fn installed_pack_root() -> Result<PathBuf> {
    wayexpand_core::Layer::Pack
        .default_dir()
        .ok_or_else(|| config_error("HOME is required to locate the local pack directory"))
}

pub(crate) fn ensure_pack_id(id: &str) -> Result<()> {
    if !wayexpand_core::is_valid_pack_id(id) {
        bail!("invalid pack id; start with a letter or digit and use only letters, digits, '.', '_' or '-'");
    }
    Ok(())
}

pub(crate) fn validate_pack_fingerprint(fingerprint: &str) -> Result<()> {
    if fingerprint.len() != 64
        || !fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        bail!("expected pack fingerprint must be 64 lowercase hexadecimal characters");
    }
    Ok(())
}

fn require_expected_pack_fingerprint(
    expected: Option<&str>,
    actual: &str,
    subject: &str,
) -> Result<()> {
    if expected.is_some_and(|fingerprint| fingerprint != actual) {
        bail!("{subject} changed since review; review the current content before proceeding");
    }
    Ok(())
}

fn pack_matches_query(inspection: &wayexpand_core::PackInspection, query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    let manifest = &inspection.manifest;
    format!(
        "{} {} {} {} {} {} {} {}",
        manifest.id,
        manifest.name,
        manifest.publisher,
        manifest.license.as_deref().unwrap_or_default(),
        manifest.attribution.as_deref().unwrap_or_default(),
        manifest.description,
        manifest.version,
        inspection.required_capabilities.join(" ")
    )
    .to_lowercase()
    .contains(&query.to_lowercase())
}

/// Valid packs found in a checked-out catalog, and how many directories did
/// not validate. The catalog is `<root>/packs` when that exists and the root
/// is not itself a pack.
pub(crate) struct CatalogScan {
    pub(crate) root: PathBuf,
    pub(crate) packs: Vec<(PathBuf, wayexpand_core::PackInspection)>,
    pub(crate) invalid: usize,
}

pub(crate) fn scan_pack_catalog(root: &Path) -> Result<CatalogScan> {
    const MAX_CATALOG_ENTRIES: usize = 512;
    let root_metadata = std::fs::symlink_metadata(root)
        .map_err(|error| config_error(format!("could not inspect pack catalog: {error}")))?;
    if !root_metadata.file_type().is_dir() || root_metadata.file_type().is_symlink() {
        bail!("pack catalog must be a real directory");
    }
    let pack_root = root.join("packs");
    let root = if std::fs::symlink_metadata(&pack_root)
        .is_ok_and(|metadata| metadata.file_type().is_dir() && !metadata.file_type().is_symlink())
        && !root.join("wayexpand-pack.toml").exists()
    {
        pack_root
    } else {
        root.to_owned()
    };
    let mut packs = Vec::new();
    let mut invalid = 0usize;
    let mut scanned_directories = 0usize;
    for entry in std::fs::read_dir(&root)
        .map_err(|error| config_error(format!("could not read pack catalog: {error}")))?
    {
        let entry = entry
            .map_err(|error| config_error(format!("could not read catalog entry: {error}")))?;
        let path = entry.path();
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => {
                invalid = invalid.saturating_add(1);
                continue;
            }
        };
        if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
            continue;
        }
        scanned_directories += 1;
        if scanned_directories > MAX_CATALOG_ENTRIES {
            bail!("pack catalog exceeds the {MAX_CATALOG_ENTRIES} directory limit");
        }
        match wayexpand_core::inspect_pack(&path) {
            Ok(inspection) => packs.push((path, inspection)),
            Err(_) => invalid = invalid.saturating_add(1),
        }
    }
    Ok(CatalogScan {
        root,
        packs,
        invalid,
    })
}

pub(crate) fn search_pack_catalog(
    root: &Path,
    query: &str,
    signers: &Path,
    json_output: bool,
) -> Result<()> {
    const MAX_SIGNATURE_CHECK_TIME: std::time::Duration = std::time::Duration::from_secs(30);
    let CatalogScan {
        root,
        packs,
        invalid: invalid_candidates,
    } = scan_pack_catalog(root)?;
    let query = query.trim().to_lowercase();
    let mut candidates = Vec::new();
    let signature_check_started = std::time::Instant::now();
    for (path, inspection) in packs {
        let manifest = &inspection.manifest;
        if !pack_matches_query(&inspection, &query) {
            continue;
        }
        let relative_path = path.strip_prefix(&root).unwrap_or(&path);
        let signature = if signature_check_started.elapsed() >= MAX_SIGNATURE_CHECK_TIME {
            serde_json::json!({
                "state": "unverified",
                "reason": "catalog signature verification time budget reached"
            })
        } else {
            match wayexpand_core::verify_pack_signature(&path, signers) {
                Ok(signer) => serde_json::json!({ "state": "verified", "signer": signer }),
                Err(wayexpand_core::PackError::Unsigned) => {
                    serde_json::json!({ "state": "unsigned" })
                }
                Err(error) => {
                    serde_json::json!({ "state": "unverified", "reason": error.to_string() })
                }
            }
        };
        candidates.push(serde_json::json!({
            "id": manifest.id,
            "version": manifest.version,
            "name": manifest.name,
            "publisher": manifest.publisher,
            "license": &manifest.license,
            "attribution": &manifest.attribution,
            "maintainer": &manifest.maintainer,
            "description": manifest.description,
            "compatibility": &manifest.compatibility,
            "risk": &manifest.risk,
            "review": manifest.review.as_ref(),
            "required_capabilities": inspection.required_capabilities,
            "allowed_actions": &manifest.allowed_actions,
            "commands": inspection.command_count,
            "hotkeys": inspection.hotkey_count,
            "signature": signature,
            "path": relative_path.display().to_string(),
        }));
    }
    candidates.sort_by(|left, right| {
        let id_order = left["id"].as_str().cmp(&right["id"].as_str());
        id_order.then_with(|| {
            let left_version = left["version"]
                .as_str()
                .and_then(|version| semver::Version::parse(version).ok());
            let right_version = right["version"]
                .as_str()
                .and_then(|version| semver::Version::parse(version).ok());
            left_version.cmp(&right_version)
        })
    });
    if json_output {
        println!(
            "{}",
            serde_json::json!({
                "query": query,
                "signers_file": signers.display().to_string(),
                "packs": candidates,
                "invalid_candidates": invalid_candidates,
            })
        );
    } else if candidates.is_empty() {
        println!("No matching packs found in {}", root.display());
    } else {
        println!("Found {} pack(s):", candidates.len());
        println!(
            "Signature results use the signer list at {}.",
            signers.display()
        );
        for pack in &candidates {
            let signature = &pack["signature"];
            let signature_label = match signature["state"].as_str().unwrap_or("unverified") {
                "verified" => format!(
                    "signature verified: {}",
                    signature["signer"].as_str().unwrap_or("unknown signer")
                ),
                "unsigned" => "unsigned".to_owned(),
                _ => format!(
                    "signature unverified: {}",
                    signature["reason"].as_str().unwrap_or("unknown error")
                ),
            };
            println!(
                "{} {} — {} by {} [{}]",
                pack["id"].as_str().unwrap_or("unknown"),
                pack["version"].as_str().unwrap_or("unknown"),
                pack["name"].as_str().unwrap_or("unknown"),
                pack["publisher"].as_str().unwrap_or("unknown"),
                signature_label
            );
            println!(
                "  license: {}; attribution: {}",
                pack["license"].as_str().unwrap_or("unspecified"),
                pack["attribution"].as_str().unwrap_or("unspecified")
            );
            let capabilities = pack["required_capabilities"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>();
            println!(
                "  capabilities: {}; commands: {}; hotkeys: {}",
                if capabilities.is_empty() {
                    "none".to_owned()
                } else {
                    capabilities.join(", ")
                },
                pack["commands"],
                pack["hotkeys"]
            );
            let allowed_actions = pack["allowed_actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>();
            if !allowed_actions.is_empty() {
                println!("  broker actions: {}", allowed_actions.join(", "));
            }
            if let Some(review) = pack["review"].as_object() {
                println!(
                    "  review record: {} on {} — {}",
                    review["reviewed_by"].as_str().unwrap_or("unknown"),
                    review["reviewed_at"].as_str().unwrap_or("unknown"),
                    review["summary"].as_str().unwrap_or("no summary")
                );
            } else {
                println!("  review record: none");
            }
            println!("  path: {}", pack["path"].as_str().unwrap_or("unknown"));
        }
        if invalid_candidates > 0 {
            println!("Skipped {invalid_candidates} invalid catalog entr(y/ies).");
        }
    }
    Ok(())
}

pub(crate) fn resolve_pack_path(path: &Path) -> PathBuf {
    if path.exists() {
        return path.to_owned();
    }
    let id = path.to_string_lossy();
    if ensure_pack_id(&id).is_ok() {
        if let Ok(root) = installed_pack_root() {
            let installed = root.join(id.as_ref());
            if installed.exists() {
                return installed;
            }
        }
    }
    path.to_owned()
}

fn installed_pack_report() -> Result<Vec<serde_json::Value>> {
    let root = installed_pack_root()?;
    let metadata = match std::fs::symlink_metadata(&root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(config_error(format!(
                "could not read pack directory: {error}"
            )))
        }
    };
    if !metadata.file_type().is_dir() {
        bail!(
            "local pack path is not a real directory: {}",
            root.display()
        );
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&root)
        .map_err(|error| config_error(format!("could not list local packs: {error}")))?
    {
        let entry =
            entry.map_err(|error| config_error(format!("could not list local packs: {error}")))?;
        let metadata = std::fs::symlink_metadata(entry.path())
            .map_err(|error| config_error(format!("could not inspect local pack: {error}")))?;
        if !metadata.file_type().is_dir() {
            continue;
        }
        let path = entry.path();
        match inspect_pack(&path) {
            Ok(inspection) => entries.push(serde_json::json!({
                "id": inspection.manifest.id,
                "name": inspection.manifest.name,
                "version": inspection.manifest.version,
                "license": inspection.manifest.license,
                "attribution": inspection.manifest.attribution,
                "path": path,
                "review": inspection.manifest.review.map(|review| format!("{} ({})", review.reviewed_by, review.reviewed_at)),
                "expansions": inspection.expansion_count,
                "valid": true,
            })),
            Err(error) => entries.push(serde_json::json!({
                "id": entry.file_name().to_string_lossy(),
                "path": path,
                "valid": false,
                "error": error.to_string(),
            })),
        }
    }
    entries.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
    Ok(entries)
}

fn remove_installed_pack(id: &str) -> Result<()> {
    ensure_pack_id(id)?;
    let root = installed_pack_root()?;
    let target = root.join(id);
    let metadata = std::fs::symlink_metadata(&target)
        .map_err(|error| config_error(format!("could not find installed pack {id}: {error}")))?;
    if !metadata.file_type().is_dir() {
        bail!(
            "installed pack path is not a real directory: {}",
            target.display()
        );
    }
    if metadata.uid() != unsafe { libc::geteuid() } {
        bail!(
            "refusing to remove pack not owned by the current user: {}",
            target.display()
        );
    }
    std::fs::remove_dir_all(&target)
        .map_err(|error| config_error(format!("could not remove installed pack: {error}")))?;
    sync_directory(&root)?;
    Ok(())
}

pub(crate) fn install_local_pack(
    source: &Path,
    inspection: &wayexpand_core::PackInspection,
    replace: bool,
    allow_downgrade: bool,
    trusted_signers: Option<&Path>,
) -> Result<PathBuf> {
    let root = installed_pack_root()?;
    // A pack whose trigger or hotkey collides with another layer makes the
    // whole layered library fail to load, and the daemon loads it at start.
    // The library the pack would produce is checked before it is activated.
    // An error the library already has without the pack is not the pack's
    // fault and does not block it; only a new or different error does.
    let id = inspection.manifest.id.clone();
    let path = default_config_path();
    let policy = load_policy()?;
    let current = wayexpand_core::EffectiveLibrary::load_with_policy(&path, &policy);
    let regresses = |candidate| match wayexpand_core::candidate_regresses(&current, candidate) {
        None => Ok(()),
        Some(error) => Err(config_error(error.safe_summary())),
    };
    let checks = PackLibraryChecks {
        candidate: &|staged: &Path| {
            regresses(wayexpand_core::EffectiveLibrary::load_candidate(
                &path,
                &policy,
                &wayexpand_core::Candidate::staged_pack(&id, staged),
            ))
        },
        activated: &|| {
            regresses(wayexpand_core::EffectiveLibrary::load_with_policy(
                &path, &policy,
            ))
        },
    };
    install_local_pack_at(
        source,
        inspection,
        replace,
        allow_downgrade,
        trusted_signers,
        &root,
        &checks,
        &PackFsOps::REAL,
    )
}

/// The effective-library checks an install runs: on the staged candidate
/// before activation, and on the live library after it (which catches a
/// layer changed concurrently).
struct PackLibraryChecks<'a> {
    candidate: &'a dyn Fn(&Path) -> Result<()>,
    activated: &'a dyn Fn() -> Result<()>,
}

/// The filesystem operations an install uses to activate and roll back,
/// replaceable in tests to inject failures.
struct PackFsOps {
    rename: fn(&Path, &Path) -> std::io::Result<()>,
    sync: fn(&Path) -> Result<()>,
}

impl PackFsOps {
    const REAL: Self = Self {
        rename: |from, to| std::fs::rename(from, to),
        sync: sync_directory,
    };
}

#[allow(clippy::too_many_arguments)]
fn install_local_pack_at(
    source: &Path,
    inspection: &wayexpand_core::PackInspection,
    replace: bool,
    allow_downgrade: bool,
    trusted_signers: Option<&Path>,
    root: &Path,
    checks: &PackLibraryChecks<'_>,
    fs_ops: &PackFsOps,
) -> Result<PathBuf> {
    let id = &inspection.manifest.id;
    ensure_pack_id(id)?;
    let parent = root
        .parent()
        .ok_or_else(|| config_error("local pack directory has no parent"))?;
    // The fleet loader validates every parent of an installed TOML file. Keep
    // the application-owned directory private as well as the packs leaf, or
    // a permissive umask could make newly installed packs unloadable.
    prepare_private_directory(parent)?;
    let root_preexisting = std::fs::symlink_metadata(root).is_ok();
    std::fs::create_dir_all(root)
        .map_err(|error| config_error(format!("could not create local pack directory: {error}")))?;
    if !root_preexisting {
        let metadata = std::fs::symlink_metadata(root).map_err(|error| {
            config_error(format!("could not inspect new pack directory: {error}"))
        })?;
        if !metadata.file_type().is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            bail!("new pack directory is not a real directory owned by the current user");
        }
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).map_err(
            |error| config_error(format!("could not secure new pack directory: {error}")),
        )?;
    }
    let root_metadata = std::fs::symlink_metadata(root).map_err(|error| {
        config_error(format!("could not inspect local pack directory: {error}"))
    })?;
    if !root_metadata.file_type().is_dir()
        || root_metadata.file_type().is_symlink()
        || root_metadata.uid() != unsafe { libc::geteuid() }
        || root_metadata.mode() & 0o022 != 0
    {
        bail!(
            "local pack directory must be a real, user-owned, non-writable-by-others directory: {} (dir={}, symlink={}, owner={}, mode={:o}, euid={})",
            root.display(), root_metadata.file_type().is_dir(), root_metadata.file_type().is_symlink(), root_metadata.uid(), root_metadata.mode() & 0o777, unsafe { libc::geteuid() }
        );
    }
    let lock_path = root.join(format!(".install-{id}.lock"));
    let _lock = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|error| config_error(format!("another install may be running for {id}, or the install lock is unavailable: {error}")))?;
    let _lock_guard = PackInstallLock(lock_path);

    let staging_root = parent.join(".wayexpand-pack-staging");
    let backup_root = parent.join("wayexpand-pack-backups");
    prepare_private_directory(&staging_root)?;
    prepare_private_directory(&backup_root)?;
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let stage = staging_root.join(format!("{id}-{}-{suffix}", std::process::id()));
    let _stage_guard = StagedPackDirectory(stage.clone());
    copy_pack_to_stage(source, &stage)?;
    let staged = inspect_pack(&stage)
        .map_err(|error| config_error(format!("copied pack failed validation: {error}")))?;
    if staged.manifest != inspection.manifest || staged.fingerprint != inspection.fingerprint {
        let _ = std::fs::remove_dir_all(&stage);
        bail!("pack source changed during installation; inspect it again and retry");
    }
    if let Some(signers) = trusted_signers {
        wayexpand_core::verify_pack_signature(&stage, signers).map_err(|error| {
            config_error(format!("copied pack signature did not verify: {error}"))
        })?;
    }

    // Validate the library this pack would produce before it is visible.
    (checks.candidate)(&stage).map_err(|error| {
        config_error(format!(
            "pack {id} was not installed: the combined library would not load with it ({error:#})"
        ))
    })?;

    let target = root.join(id);
    let existing_metadata = std::fs::symlink_metadata(&target);
    let mut backup = None;
    match existing_metadata {
        Ok(metadata) => {
            if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
                let _ = std::fs::remove_dir_all(&stage);
                bail!(
                    "refusing to replace non-directory or symlink pack path: {}",
                    target.display()
                );
            }
            if !replace {
                let _ = std::fs::remove_dir_all(&stage);
                bail!("pack {id} is already installed; use `pack install --replace` to update it");
            }
            let current = inspect_pack(&target).map_err(|error| {
                config_error(format!(
                    "installed pack must validate before replacement: {error}"
                ))
            })?;
            let current_version =
                semver::Version::parse(&current.manifest.version).map_err(|error| {
                    config_error(format!("installed pack has invalid version: {error}"))
                })?;
            let incoming_version =
                semver::Version::parse(&inspection.manifest.version).map_err(|error| {
                    config_error(format!("incoming pack has invalid version: {error}"))
                })?;
            if incoming_version < current_version && !allow_downgrade {
                let _ = std::fs::remove_dir_all(&stage);
                bail!("refusing pack downgrade from {} to {}; install a higher version or remove the pack first", current.manifest.version, inspection.manifest.version);
            }
            let backup_path =
                backup_root.join(format!("{id}-{}-{suffix}", current.manifest.version));
            (fs_ops.rename)(&target, &backup_path).map_err(|error| {
                config_error(format!(
                    "pack {id} was not installed: could not set the previous version aside: {error}"
                ))
            })?;
            backup = Some(backup_path);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(config_error(format!(
                "could not inspect installation target: {error}"
            )));
        }
    }
    if let Err(error) = (fs_ops.rename)(&stage, &target) {
        let restored = match &backup {
            Some(backup) => restore_previous_pack(fs_ops, root, backup, &target),
            None => Ok(()),
        };
        return Err(match restored {
            Ok(()) => config_error(format!(
                "pack {id} was not installed: could not activate it ({error}); the previous state is unchanged"
            )),
            Err(recovery) => config_error(format!(
                "pack {id} was not installed: could not activate it ({error}), and {recovery}"
            )),
        });
    }
    (fs_ops.sync)(root).map_err(|error| {
        config_error(format!(
            "pack {id} was activated, but its directory could not be synced ({error:#}); verify it with `wayexpand pack list` before relying on it"
        ))
    })?;
    // The candidate validated; this catches a layer that changed meanwhile.
    if let Err(error) = (checks.activated)() {
        let rejected = backup_root.join(format!("{id}-rejected-{suffix}"));
        if let Err(remove_error) = (fs_ops.rename)(&target, &rejected) {
            return Err(config_error(format!(
                "pack {id} breaks the combined library ({error:#}), and it could not be deactivated ({remove_error}); remove {} by hand{}",
                target.display(),
                backup
                    .as_ref()
                    .map(|backup| format!(" and move {} back to it", backup.display()))
                    .unwrap_or_default()
            )));
        }
        let restored = match &backup {
            Some(backup) => restore_previous_pack(fs_ops, root, backup, &target),
            None => (fs_ops.sync)(root).map_err(|sync| {
                format!(
                    "the removal could not be synced ({sync:#}); check that {} is gone",
                    target.display()
                )
            }),
        };
        // The rejected copy is deleted only once the previous version is
        // back; until then it may be the only copy someone needs.
        return Err(match restored {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&rejected);
                config_error(format!(
                    "pack {id} was not installed: the combined library would not load with it ({error:#}); the previous state was restored"
                ))
            }
            Err(recovery) => config_error(format!(
                "pack {id} breaks the combined library ({error:#}); it was deactivated (kept at {}), but {recovery}",
                rejected.display()
            )),
        });
    }
    Ok(target)
}

/// Put the previous version of a pack back at `target` after a failed
/// install, and make that durable. The message on failure says where the
/// previous version is and how to restore it by hand.
fn restore_previous_pack(
    fs_ops: &PackFsOps,
    root: &Path,
    backup: &Path,
    target: &Path,
) -> std::result::Result<(), String> {
    if std::fs::symlink_metadata(target).is_ok() {
        return Err(format!(
            "something else now occupies {}; the previous version is kept at {}: compare and restore it by hand",
            target.display(),
            backup.display()
        ));
    }
    (fs_ops.rename)(backup, target).map_err(|error| {
        format!(
            "the previous version could not be restored ({error}); it is kept at {}: move it back to {} by hand",
            backup.display(),
            target.display()
        )
    })?;
    (fs_ops.sync)(root).map_err(|error| {
        format!(
            "the previous version was restored, but the directory could not be synced ({error:#}); check {} before relying on it",
            target.display()
        )
    })
}

struct PackInstallLock(PathBuf);

impl Drop for PackInstallLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct StagedPackDirectory(PathBuf);

impl Drop for StagedPackDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn prepare_private_directory(path: &Path) -> Result<()> {
    let preexisting = std::fs::symlink_metadata(path).is_ok();
    std::fs::create_dir_all(path).map_err(|error| {
        config_error(format!("could not create private pack directory: {error}"))
    })?;
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| config_error(format!("could not inspect pack directory: {error}")))?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != unsafe { libc::geteuid() }
        || (preexisting && metadata.mode() & 0o022 != 0)
    {
        bail!(
            "pack staging/backup directory must be user-owned and not writable by others: {}",
            path.display()
        );
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
        config_error(format!("could not secure pack staging directory: {error}"))
    })?;
    Ok(())
}

fn copy_pack_to_stage(source: &Path, stage: &Path) -> Result<()> {
    std::fs::create_dir(stage).map_err(|error| {
        config_error(format!("could not create pack staging directory: {error}"))
    })?;
    std::fs::set_permissions(stage, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
        config_error(format!("could not secure pack staging directory: {error}"))
    })?;
    copy_pack_file(
        &source.join("wayexpand-pack.toml"),
        &stage.join("wayexpand-pack.toml"),
    )?;
    let signature = source.join(wayexpand_core::SIGNATURE_FILE);
    if std::fs::symlink_metadata(&signature).is_ok() {
        copy_pack_file(&signature, &stage.join(wayexpand_core::SIGNATURE_FILE))?;
    }
    let source_snippets = source.join("snippets");
    let metadata = std::fs::symlink_metadata(&source_snippets)
        .map_err(|error| config_error(format!("could not inspect pack snippets: {error}")))?;
    if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
        bail!("pack snippets path is not a real directory");
    }
    let target_snippets = stage.join("snippets");
    std::fs::create_dir(&target_snippets).map_err(|error| {
        config_error(format!(
            "could not create staged snippets directory: {error}"
        ))
    })?;
    std::fs::set_permissions(&target_snippets, std::fs::Permissions::from_mode(0o700)).map_err(
        |error| {
            config_error(format!(
                "could not secure staged snippets directory: {error}"
            ))
        },
    )?;
    for entry in std::fs::read_dir(&source_snippets)
        .map_err(|error| config_error(format!("could not read pack snippets: {error}")))?
    {
        let entry =
            entry.map_err(|error| config_error(format!("could not read pack snippet: {error}")))?;
        if entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "toml")
        {
            copy_pack_file(&entry.path(), &target_snippets.join(entry.file_name()))?;
        }
    }
    for directory in ["examples", "tests"] {
        let auxiliary_source = source.join(directory);
        match std::fs::symlink_metadata(&auxiliary_source) {
            Ok(_) => copy_pack_auxiliary_tree(&auxiliary_source, &stage.join(directory))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(config_error(format!(
                    "could not inspect pack {directory} directory: {error}"
                )))
            }
        }
    }
    Ok(())
}

fn copy_pack_auxiliary_tree(source: &Path, target: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(source)
        .map_err(|error| config_error(format!("could not inspect pack fixture: {error}")))?;
    if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
        bail!("pack examples and tests must be regular directories");
    }
    std::fs::create_dir(target).map_err(|error| {
        config_error(format!("could not stage pack fixture directory: {error}"))
    })?;
    std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
        config_error(format!("could not secure pack fixture directory: {error}"))
    })?;
    for entry in std::fs::read_dir(source)
        .map_err(|error| config_error(format!("could not read pack fixture directory: {error}")))?
    {
        let entry =
            entry.map_err(|error| config_error(format!("could not read pack fixture: {error}")))?;
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());
        let metadata = std::fs::symlink_metadata(&source_path)
            .map_err(|error| config_error(format!("could not inspect pack fixture: {error}")))?;
        if metadata.file_type().is_dir() {
            copy_pack_auxiliary_tree(&source_path, &target_path)?;
        } else if metadata.file_type().is_file() && !metadata.file_type().is_symlink() {
            copy_pack_file(&source_path, &target_path)?;
        } else {
            bail!("pack examples and tests may contain only regular files and directories");
        }
    }
    Ok(())
}

fn copy_pack_file(source: &Path, target: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(source)
        .map_err(|error| config_error(format!("could not inspect pack file: {error}")))?;
    if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
        bail!(
            "pack installation accepts regular files only: {}",
            source.display()
        );
    }
    let mut input = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source)
        .map_err(|error| config_error(format!("could not open pack file: {error}")))?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(target)
        .map_err(|error| config_error(format!("could not create staged pack file: {error}")))?;
    let mut contents = Vec::new();
    Read::by_ref(&mut input)
        .take(1024 * 1024 + 1)
        .read_to_end(&mut contents)
        .map_err(|error| config_error(format!("could not copy pack file: {error}")))?;
    if contents.len() > 1024 * 1024 {
        bail!("pack file exceeds the 1 MiB staging limit");
    }
    output
        .write_all(&contents)
        .map_err(|error| config_error(format!("could not write staged pack file: {error}")))?;
    output
        .sync_all()
        .map_err(|error| config_error(format!("could not sync staged pack file: {error}")))?;
    Ok(())
}

pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    std::fs::File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| config_error(format!("could not sync pack directory: {error}")))
}

fn latest_pack_backup(installed_path: &Path) -> Result<PathBuf> {
    let id = installed_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| config_error("installed pack path has no valid id"))?;
    let root = installed_path
        .parent()
        .ok_or_else(|| config_error("installed pack path has no parent"))?
        .parent()
        .ok_or_else(|| config_error("installed pack path has no backup root"))?
        .join("wayexpand-pack-backups");
    let metadata = std::fs::symlink_metadata(&root)
        .map_err(|error| config_error(format!("could not inspect pack backups: {error}")))?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o022 != 0
    {
        bail!("pack backup directory is not a private user-owned directory");
    }
    let prefix = format!("{id}-");
    let mut candidates = Vec::new();
    for entry in std::fs::read_dir(&root)
        .map_err(|error| config_error(format!("could not list pack backups: {error}")))?
    {
        let entry = entry
            .map_err(|error| config_error(format!("could not read pack backup entry: {error}")))?;
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if let Some((backup_id, timestamp)) = name_text.rsplit_once('-') {
            if !backup_id.starts_with(&prefix)
                || timestamp.is_empty()
                || !timestamp.bytes().all(|byte| byte.is_ascii_digit())
            {
                continue;
            }
            let metadata = std::fs::symlink_metadata(entry.path())
                .map_err(|error| config_error(format!("could not inspect pack backup: {error}")))?;
            if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() {
                if let Ok(timestamp) = timestamp.parse::<u128>() {
                    candidates.push((timestamp, entry.path()));
                }
            }
        }
    }
    candidates
        .into_iter()
        .max_by_key(|(timestamp, _)| *timestamp)
        .map(|(_, path)| path)
        .ok_or_else(|| config_error(format!("no rollback backup exists for pack {id}")))
}

fn print_pack_diff(installed: &Path, candidate: &Path) -> Result<()> {
    let old_manifest = inspect_pack(installed)
        .map_err(|error| config_error(format!("installed pack is invalid: {error}")))?;
    let new_manifest = inspect_pack(candidate)
        .map_err(|error| config_error(format!("candidate pack is invalid: {error}")))?;
    if old_manifest.manifest.id != new_manifest.manifest.id {
        bail!("candidate pack id does not match installed id");
    }
    println!(
        "{} {} → {}",
        old_manifest.manifest.id, old_manifest.manifest.version, new_manifest.manifest.version
    );
    for (label, old, new) in [
        (
            "name",
            &old_manifest.manifest.name,
            &new_manifest.manifest.name,
        ),
        (
            "publisher",
            &old_manifest.manifest.publisher,
            &new_manifest.manifest.publisher,
        ),
        (
            "description",
            &old_manifest.manifest.description,
            &new_manifest.manifest.description,
        ),
    ] {
        if old != new {
            println!("manifest {label}: {old:?} → {new:?}");
        }
    }
    if old_manifest.manifest.maintainer != new_manifest.manifest.maintainer {
        println!(
            "maintainer: {:?} → {:?}",
            old_manifest.manifest.maintainer, new_manifest.manifest.maintainer
        );
    }
    if old_manifest.manifest.compatibility != new_manifest.manifest.compatibility {
        println!(
            "compatibility: {:?} → {:?}",
            old_manifest.manifest.compatibility, new_manifest.manifest.compatibility
        );
    }
    if old_manifest.manifest.risk != new_manifest.manifest.risk {
        println!(
            "risk classification: {:?} → {:?}",
            old_manifest.manifest.risk, new_manifest.manifest.risk
        );
    }
    println!(
        "capabilities: {} → {}",
        old_manifest.required_capabilities.join(", "),
        new_manifest.required_capabilities.join(", ")
    );
    println!(
        "candidate signature: {} (verification occurs during install)",
        if new_manifest.signed {
            "present"
        } else {
            "unsigned"
        }
    );
    if old_manifest.manifest.allowed_actions != new_manifest.manifest.allowed_actions {
        println!(
            "allowed broker actions: {:?} → {:?}",
            old_manifest.manifest.allowed_actions, new_manifest.manifest.allowed_actions
        );
    }
    if old_manifest.manifest.capabilities != new_manifest.manifest.capabilities {
        println!(
            "declared capabilities: {:?} → {:?}",
            old_manifest.manifest.capabilities, new_manifest.manifest.capabilities
        );
    }
    let old_files = pack_review_files(installed)?;
    let new_files = pack_review_files(candidate)?;
    let names: std::collections::BTreeSet<_> = old_files.keys().chain(new_files.keys()).collect();
    for name in names {
        match (old_files.get(name), new_files.get(name)) {
            (None, Some(content)) => {
                println!("--- /dev/null\n+++ {}", terminal_safe(name));
                for line in content.lines() {
                    println!("+{}", terminal_safe(line));
                }
            }
            (Some(content), None) => {
                println!("--- {}\n+++ /dev/null", terminal_safe(name));
                for line in content.lines() {
                    println!("-{}", terminal_safe(line));
                }
            }
            (Some(old), Some(new)) if old != new => {
                let name = terminal_safe(name);
                println!("--- {name} (installed)\n+++ {name} (candidate)");
                let old_lines: Vec<_> = old.lines().collect();
                let new_lines: Vec<_> = new.lines().collect();
                let prefix = old_lines
                    .iter()
                    .zip(&new_lines)
                    .take_while(|(left, right)| left == right)
                    .count();
                let suffix = old_lines[prefix..]
                    .iter()
                    .rev()
                    .zip(new_lines[prefix..].iter().rev())
                    .take_while(|(left, right)| left == right)
                    .count();
                for line in &old_lines[prefix..old_lines.len().saturating_sub(suffix)] {
                    println!("-{}", terminal_safe(line));
                }
                for line in &new_lines[prefix..new_lines.len().saturating_sub(suffix)] {
                    println!("+{}", terminal_safe(line));
                }
            }
            _ => {}
        }
    }
    println!(
        "permission disclosure: {} command(s), {} hotkey(s), capabilities [{}]",
        new_manifest.command_count,
        new_manifest.hotkey_count,
        new_manifest.required_capabilities.join(", ")
    );
    Ok(())
}

fn pack_diff_report(installed: &Path, candidate: &Path) -> Result<serde_json::Value> {
    let before = inspect_pack(installed)
        .map_err(|error| config_error(format!("installed pack is invalid: {error}")))?;
    let after = inspect_pack(candidate)
        .map_err(|error| config_error(format!("candidate pack is invalid: {error}")))?;
    if before.manifest.id != after.manifest.id {
        bail!("candidate pack id does not match installed id");
    }
    let old_files = pack_review_files(installed)?;
    let new_files = pack_review_files(candidate)?;
    let paths: std::collections::BTreeSet<_> =
        old_files.keys().chain(new_files.keys()).cloned().collect();
    let changed_files = paths
        .into_iter()
        .filter_map(|path| match (old_files.get(&path), new_files.get(&path)) {
            (None, Some(after)) => {
                Some(serde_json::json!({"path":path,"change":"added","before":null,"after":after}))
            }
            (Some(before), None) => Some(
                serde_json::json!({"path":path,"change":"removed","before":before,"after":null}),
            ),
            (Some(before), Some(after)) if before != after => Some(
                serde_json::json!({"path":path,"change":"modified","before":before,"after":after}),
            ),
            _ => None,
        })
        .collect::<Vec<_>>();
    Ok(serde_json::json!({
        "schema_version": 1,
        "command": "pack diff",
        "ok": true,
        "changed": !changed_files.is_empty() || before.manifest != after.manifest,
        "pack_id": before.manifest.id,
        "from": {"version": before.manifest.version, "fingerprint": before.fingerprint, "manifest": before.manifest},
        "to": {"version": after.manifest.version, "fingerprint": after.fingerprint, "manifest": after.manifest, "signature": if after.signed {"present_unverified"} else {"unsigned"}},
        "permissions": {"commands": after.command_count, "hotkeys": after.hotkey_count, "capabilities": after.required_capabilities},
        "changed_files": changed_files,
    }))
}

fn pack_review_files(root: &Path) -> Result<std::collections::BTreeMap<String, String>> {
    let mut files = std::collections::BTreeMap::new();
    let snippets = root.join("snippets");
    let metadata = std::fs::symlink_metadata(&snippets)
        .map_err(|error| config_error(format!("could not inspect pack snippets: {error}")))?;
    if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
        bail!("pack snippets path is not a real directory");
    }
    collect_pack_snippet_review_files(root, &snippets, &mut files)?;
    for directory in ["examples", "tests"] {
        let path = root.join(directory);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_dir() => {
                collect_pack_review_files(root, &path, &mut files)?;
            }
            Ok(_) => bail!("pack {directory} path is not a real directory"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(config_error(format!(
                    "could not inspect pack {directory}: {error}"
                )))
            }
        }
    }
    Ok(files)
}

fn collect_pack_snippet_review_files(
    root: &Path,
    directory: &Path,
    files: &mut std::collections::BTreeMap<String, String>,
) -> Result<()> {
    for entry in std::fs::read_dir(directory)
        .map_err(|error| config_error(format!("could not read pack snippets: {error}")))?
    {
        let entry = entry
            .map_err(|error| config_error(format!("could not read snippet entry: {error}")))?;
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| config_error(format!("could not inspect snippet file: {error}")))?;
        if metadata.file_type().is_symlink() {
            bail!("pack snippet directories may not contain symlinks");
        }
        if metadata.is_dir() {
            collect_pack_snippet_review_files(root, &path, files)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "toml")
        {
            if !metadata.is_file() || metadata.len() > 1024 * 1024 {
                bail!(
                    "snippet file {} is not a regular file within the size limit",
                    path.display()
                );
            }
            let name = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
                .map_err(|error| {
                    config_error(format!(
                        "could not safely open snippet file {name}: {error}"
                    ))
                })?;
            let mut content = String::new();
            file.take(1024 * 1024 + 1)
                .read_to_string(&mut content)
                .map_err(|error| {
                    config_error(format!("could not read snippet file {name}: {error}"))
                })?;
            if content.len() > 1024 * 1024 {
                bail!("snippet file {name} exceeds the 1 MiB display limit");
            }
            files.insert(name, content);
        }
    }
    Ok(())
}

fn collect_pack_review_files(
    root: &Path,
    directory: &Path,
    files: &mut std::collections::BTreeMap<String, String>,
) -> Result<()> {
    for entry in std::fs::read_dir(directory)
        .map_err(|error| config_error(format!("could not read pack review files: {error}")))?
    {
        let entry = entry
            .map_err(|error| config_error(format!("could not read pack review entry: {error}")))?;
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
            config_error(format!("could not inspect pack review file: {error}"))
        })?;
        if metadata.file_type().is_dir() {
            collect_pack_review_files(root, &path, files)?;
        } else if metadata.file_type().is_file() && !metadata.file_type().is_symlink() {
            if metadata.len() > 1024 * 1024 {
                bail!("pack review file exceeds the 1 MiB display limit");
            }
            let name = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)
                .map_err(|error| config_error(format!("could not safely open {name}: {error}")))?;
            let mut content = String::new();
            file.take(1024 * 1024 + 1)
                .read_to_string(&mut content)
                .map_err(|error| config_error(format!("could not read {name}: {error}")))?;
            if content.len() > 1024 * 1024 {
                bail!("pack review file exceeds the 1 MiB display limit");
            }
            files.insert(name, content);
        } else {
            bail!("pack review directories may contain only regular files and directories");
        }
    }
    Ok(())
}

pub(crate) fn pack_command(args: Args) -> Result<()> {
    const USAGE: &str = "usage: wayexpand pack lint <directory> [--json] [--require-signature] [--signers FILE]\n       wayexpand pack test <directory> [--json]\n       wayexpand pack inspect <directory-or-registered-catalog/pack-id-or-espanso:package> [--json] [--signers FILE]\n       wayexpand pack search <query> | <catalog-directory> [query] [--json] [--signers FILE]\n       wayexpand pack install <directory-or-registered-catalog/pack-id-or-espanso:package> [--replace [--allow-downgrade]] [--allow-actions] [--expected-fingerprint SHA256] [--signers FILE]\n       wayexpand pack diff <installed-id> <candidate-directory> [--json]\n       wayexpand pack rollback-review <installed-id> --json [--signers FILE]\n       wayexpand pack rollback <installed-id> [--allow-actions] [--expected-fingerprint SHA256] [--signers FILE]\n       wayexpand pack list [--json] | path <id> | remove <id>\n       wayexpand pack lock [--check [--json]] [--lock FILE]\n       wayexpand pack outdated <catalog-directory-or-name> [--json] [--signers FILE]\n       wayexpand pack update <catalog-directory> <id> | <registered-catalog>/<id> [--allow-actions] [--expected-fingerprint SHA256] [--signers FILE]\n       wayexpand pack sync <catalog-directory> [--lock FILE] [--allow-actions] [--signers FILE]\n       wayexpand pack sign <directory> --key FILE";
    let mut rest: Vec<String> = args.collect();
    if rest
        .first()
        .is_some_and(|action| matches!(action.as_str(), "lint" | "test"))
    {
        let action = rest.remove(0);
        return super::pack_quality::pack_quality_command(&action, rest);
    }
    let key = take_option(&mut rest, "--key")?;
    let signers_override = take_option(&mut rest, "--signers")?;
    let expected_fingerprint = take_option(&mut rest, "--expected-fingerprint")?;
    if let Some(fingerprint) = expected_fingerprint.as_deref() {
        validate_pack_fingerprint(fingerprint)?;
    }
    let replace = take_flag(&mut rest, "--replace");
    let allow_downgrade = take_flag(&mut rest, "--allow-downgrade");
    let allow_actions = take_flag(&mut rest, "--allow-actions");
    let requested_json = take_json_flag(&mut rest);
    let lock_file = take_option(&mut rest, "--lock")?;
    let check = take_flag(&mut rest, "--check");
    let lock_action = rest.first().map(String::as_str);
    if !matches!(lock_action, Some("lock" | "sync")) && lock_file.is_some() {
        usage_bail!("--lock is only valid for `wayexpand pack lock` and `pack sync`");
    }
    if lock_action != Some("lock") && check {
        usage_bail!("--check is only valid for `wayexpand pack lock`");
    }
    match (lock_action, rest.len()) {
        (Some("lock"), 1) => {
            if key.is_some()
                || signers_override.is_some()
                || expected_fingerprint.is_some()
                || replace
                || allow_downgrade
                || allow_actions
            {
                usage_bail!("pack lock accepts only --check, --json and --lock");
            }
            return super::pack_lock::lock_command(lock_file, check, requested_json);
        }
        (Some("outdated"), 2) => {
            if key.is_some()
                || expected_fingerprint.is_some()
                || replace
                || allow_downgrade
                || allow_actions
            {
                usage_bail!("pack outdated accepts only --json and --signers");
            }
            let requested = Path::new(&rest[1]);
            let catalog = super::library::resolve_registered_catalog(requested)?
                .unwrap_or_else(|| resolve_pack_path(requested));
            return super::pack_lock::outdated_command(&catalog, signers_override, requested_json);
        }
        (Some("update"), 2) => {
            if key.is_some() || replace || allow_downgrade || requested_json || lock_file.is_some()
            {
                usage_bail!("pack update accepts only --allow-actions, --expected-fingerprint and --signers");
            }
            let reference = Path::new(&rest[1]);
            let Some((catalog_name, id)) = rest[1].split_once('/') else {
                usage_bail!("use `wayexpand pack update <catalog>/<pack-id>`");
            };
            let catalog = super::library::resolve_registered_catalog(Path::new(catalog_name))?
                .ok_or_else(|| {
                    usage_error("pack update short references require a registered catalog")
                })?;
            let candidate =
                super::library::resolve_registered_reference(reference)?.ok_or_else(|| {
                    usage_error("pack update requires a registered `catalog/pack-id` reference")
                })?;
            let candidate_id = wayexpand_core::inspect_pack(&candidate)
                .map_err(|error| config_error(format!("catalog pack is invalid: {error}")))?
                .manifest
                .id;
            if candidate_id != id {
                bail!("pack reference does not match the candidate manifest id");
            }
            return super::pack_lock::update_command(
                &catalog,
                id,
                expected_fingerprint.as_deref(),
                allow_actions,
                signers_override,
            );
        }
        (Some("update"), 3) => {
            if key.is_some() || replace || allow_downgrade || requested_json {
                usage_bail!(
                    "pack update accepts only --allow-actions, --expected-fingerprint and --signers"
                );
            }
            let catalog = resolve_pack_path(Path::new(&rest[1]));
            return super::pack_lock::update_command(
                &catalog,
                &rest[2],
                expected_fingerprint.as_deref(),
                allow_actions,
                signers_override,
            );
        }
        (Some("sync"), 2) => {
            if key.is_some()
                || expected_fingerprint.is_some()
                || replace
                || allow_downgrade
                || requested_json
            {
                usage_bail!("pack sync accepts only --lock, --allow-actions and --signers");
            }
            let catalog = resolve_pack_path(Path::new(&rest[1]));
            return super::pack_lock::sync_command(
                &catalog,
                lock_file,
                allow_actions,
                signers_override,
            );
        }
        (Some("lock" | "outdated" | "update" | "sync"), _) => usage_bail!("{USAGE}"),
        _ => {}
    }
    if rest
        .first()
        .is_some_and(|action| action == "rollback-review")
    {
        if rest.len() != 2
            || !requested_json
            || key.is_some()
            || expected_fingerprint.is_some()
            || replace
            || allow_downgrade
            || allow_actions
            || lock_file.is_some()
            || check
        {
            usage_bail!(
                "usage: wayexpand pack rollback-review <installed-id> --json [--signers FILE]"
            );
        }
        let id = &rest[1];
        ensure_pack_id(id)?;
        let trust = super::pack_trust::PackTrust::load(signers_override)?;
        let target = installed_pack_root()?.join(id);
        let current = inspect_pack(&target)
            .map_err(|error| config_error(format!("installed pack is invalid: {error}")))?;
        if current.manifest.id != *id {
            bail!("installed pack identity does not match requested id");
        }
        let backup = latest_pack_backup(&target)?;
        let inspection = inspect_pack(&backup)
            .map_err(|error| config_error(format!("rollback pack is invalid: {error}")))?;
        if inspection.manifest.id != *id {
            bail!("rollback backup identity does not match installed pack id");
        }
        let policy = &trust.policy;
        let override_refusal = pack_signers_override_refusal(policy, !trust.policy_signers);
        let signatures_required = policy.safe_mode && policy.require_signed_packs;
        let signer_file_error = if trust.policy_signers && signatures_required {
            wayexpand_core::trusted_signers_file(&trust.signers).err()
        } else {
            None
        };
        let signature = if !inspection.signed {
            serde_json::json!({ "state": "unsigned" })
        } else if let Some(reason) = override_refusal.as_ref() {
            serde_json::json!({ "state": "blocked_by_policy", "reason": reason })
        } else if let Some(error) = signer_file_error.as_ref() {
            serde_json::json!({ "state": "untrusted_signer_file", "reason": error.to_string() })
        } else {
            match wayexpand_core::verify_pack_signature(&backup, &trust.signers) {
                Ok(signer) => serde_json::json!({
                    "state": "verified",
                    "signer": signer,
                    "signer_file": trust.signers.display().to_string(),
                    "signer_file_source": if trust.policy_signers { "configured" } else { "explicit" },
                }),
                Err(error) => serde_json::json!({
                    "state": "unverified",
                    "reason": error.to_string(),
                }),
            }
        };
        println!(
            "{}",
            serde_json::json!({
                "manifest": inspection.manifest,
                "backup_path": backup.display().to_string(),
                "fingerprint": inspection.fingerprint,
                "snippet_files": inspection.snippet_files,
                "expansion_count": inspection.expansion_count,
                "hotkey_count": inspection.hotkey_count,
                "commands": inspection.command_count,
                "required_capabilities": inspection.required_capabilities,
                "expansions": inspection.expansions,
                "hotkeys": inspection.hotkeys,
                "signature": signature,
                "install_policy": {
                    "safe_mode": policy.safe_mode,
                    "signature_required": signatures_required,
                    "pack_allowed": !policy.safe_mode || policy.pack_allowed(id),
                    "commands_allowed": !policy.safe_mode || !policy.disable_commands,
                    "hotkeys_allowed": !policy.safe_mode || !policy.disable_hotkeys,
                    "explicit_action_consent_required": inspection.command_count > 0 || inspection.hotkey_count > 0,
                    "signer_override_refused": override_refusal,
                },
            })
        );
        return Ok(());
    }
    // `list` takes no positional path; normalize it to the shared two-field
    // parser shape used by the other pack actions.
    if rest.as_slice() == ["list"] {
        rest.push(String::new());
    }
    if rest.first().is_some_and(|action| action == "diff") {
        if rest.len() != 3 {
            usage_bail!("{USAGE}");
        }
        if key.is_some()
            || signers_override.is_some()
            || expected_fingerprint.is_some()
            || replace
            || allow_downgrade
            || allow_actions
        {
            usage_bail!("pack diff does not accept install or signing options");
        }
        // `diff` compares an installed pack with a candidate directory.
        // Keep the pair explicit so the caller cannot accidentally compare
        // two arbitrary paths without identifying the installed baseline.
        let id = &rest[1];
        ensure_pack_id(id)?;
        let installed = installed_pack_root()?.join(id);
        let candidate = resolve_pack_path(Path::new(&rest[2]));
        if requested_json {
            println!("{}", pack_diff_report(&installed, &candidate)?);
        } else {
            print_pack_diff(&installed, &candidate)?;
        }
        return Ok(());
    }
    if rest.first().is_some_and(|action| action == "search") {
        if !(2..=3).contains(&rest.len())
            || key.is_some()
            || expected_fingerprint.is_some()
            || replace
            || allow_downgrade
            || allow_actions
        {
            usage_bail!("{USAGE}");
        }
        let policy = load_policy()
            .map_err(|error| config_error(format!("organization policy is invalid: {error}")))?;
        let policy_signers = signers_override.is_none();
        if let Some(refusal) = pack_signers_override_refusal(&policy, !policy_signers) {
            bail!("{refusal}");
        }
        let signers = signers_override
            .as_deref()
            .map(Path::new)
            .unwrap_or_else(|| Path::new(&policy.pack_signers_file));
        if policy_signers && policy.safe_mode && policy.require_signed_packs {
            wayexpand_core::trusted_signers_file(signers)
                .map_err(|error| config_error(format!("pack signer trust is invalid: {error}")))?;
        }
        let requested_catalog = Path::new(&rest[1]);
        let registered_catalog = super::library::resolve_registered_catalog(requested_catalog)?;
        // A bare word is the common search form, even if a same-named
        // directory happens to exist in the current working directory. Use
        // `./catalog` or an absolute path when the intended argument is a
        // local catalog.
        if rest.len() == 2 && !rest[1].contains('/') && registered_catalog.is_none() {
            search_registered_pack_catalogs(&rest[1], signers, requested_json)?;
            return Ok(());
        }
        let catalog = registered_catalog.unwrap_or_else(|| resolve_pack_path(requested_catalog));
        let query = rest.get(2).map(String::as_str).unwrap_or_default();
        search_pack_catalog(&catalog, query, signers, requested_json)?;
        return Ok(());
    }
    let [action, path] = rest.as_slice() else {
        usage_bail!("{USAGE}");
    };
    if replace && action != "install" {
        usage_bail!("--replace is only valid for `wayexpand pack install`");
    }
    if expected_fingerprint.is_some() && action != "install" && action != "rollback" {
        usage_bail!(
            "--expected-fingerprint is only valid for `wayexpand pack install` or `pack rollback`"
        );
    }
    if allow_downgrade && (action != "install" || !replace) {
        usage_bail!("--allow-downgrade requires `wayexpand pack install --replace`");
    }
    if allow_actions && action != "install" && action != "rollback" {
        usage_bail!(
            "--allow-actions is only valid for `wayexpand pack install` or `pack rollback`"
        );
    }
    if requested_json && action != "list" && action != "inspect" {
        usage_bail!("--json is only supported by `wayexpand pack list` and `pack inspect`");
    }
    let hub_pack = if matches!(action.as_str(), "inspect" | "install") {
        match super::espanso_hub::parse_reference(path) {
            Some(reference) => {
                let converted = super::espanso_hub::convert_reference(&reference?)?;
                super::espanso_hub::print_conversion_summary(&converted);
                Some(converted)
            }
            None => None,
        }
    } else {
        None
    };
    let requested_path = PathBuf::from(path);
    let path = match action.as_str() {
        _ if hub_pack.is_some() => hub_pack.as_ref().unwrap().directory.clone(),
        "inspect" => {
            if requested_path.exists() {
                resolve_pack_path(&requested_path)
            } else {
                super::library::resolve_registered_reference(&requested_path)?
                    .unwrap_or_else(|| resolve_pack_path(&requested_path))
            }
        }
        "verify" | "sign" | "import" => resolve_pack_path(&requested_path),
        "install" => {
            if requested_path.exists() {
                resolve_pack_path(&requested_path)
            } else {
                super::library::resolve_registered_reference(&requested_path)?
                    .unwrap_or_else(|| resolve_pack_path(&requested_path))
            }
        }
        _ => requested_path.clone(),
    };
    let trust = super::pack_trust::PackTrust::load(signers_override)?;
    let policy = &trust.policy;
    let policy_signers = trust.policy_signers;
    let signers = trust.signers.clone();
    let check_signature = || trust.verify(&path);
    match action.as_str() {
        "list" => {
            let packs = installed_pack_report()?;
            if requested_json {
                println!("{}", serde_json::json!({ "packs": packs }));
            } else if packs.is_empty() {
                println!("No local packs installed. Install one with `wayexpand pack install ./packs/<name>`. ");
            } else {
                for pack in packs {
                    println!(
                        "{} {} — {} [{}]",
                        pack["id"].as_str().unwrap_or("unknown"),
                        pack["version"].as_str().unwrap_or("invalid"),
                        pack["name"].as_str().unwrap_or("Invalid pack"),
                        pack["review"].as_str().unwrap_or("unreviewed")
                    );
                }
                println!("Edit local TOML under the pack path; use `wayexpand validate --fleet` after changes.");
            }
        }
        "path" => {
            let id = path.to_string_lossy();
            ensure_pack_id(&id)?;
            let target = installed_pack_root()?.join(id.as_ref());
            inspect_pack(&target)
                .map_err(|error| config_error(format!("installed pack is invalid: {error}")))?;
            println!("{}", target.display());
        }
        "remove" => {
            let id = path.to_string_lossy();
            ensure_pack_id(&id)?;
            remove_installed_pack(&id)?;
            println!("removed local pack {id}");
            super::pack_lock::refresh_default_lock();
            let _ = control_operation(wayexpand_core::DaemonOperation::Reload);
        }
        "rollback" => {
            ensure_pack_id(path.to_string_lossy().as_ref())?;
            let target = installed_pack_root()?.join(&path);
            let backup = latest_pack_backup(&target)?;
            let inspection = inspect_pack(&backup)
                .map_err(|error| config_error(format!("rollback pack is invalid: {error}")))?;
            if inspection.manifest.id != path.to_string_lossy() {
                bail!("rollback backup identity does not match installed pack id");
            }
            require_expected_pack_fingerprint(
                expected_fingerprint.as_deref(),
                &inspection.fingerprint,
                "rollback backup",
            )?;
            let required = policy.safe_mode && policy.require_signed_packs;
            if let Some(refusal) = pack_signers_override_refusal(policy, !policy_signers) {
                bail!("{refusal}");
            }
            let verified = if policy_signers {
                wayexpand_core::trusted_signers_file(&signers)
                    .and_then(|()| wayexpand_core::verify_pack_signature(&backup, &signers))
            } else {
                wayexpand_core::verify_pack_signature(&backup, &signers)
            };
            let signer = match verified {
                Ok(signer) => Some(signer),
                Err(wayexpand_core::PackError::Unsigned) if !required => None,
                Err(error) if !required && !signers.exists() => {
                    eprintln!("warning: rollback signature not verified ({error})");
                    None
                }
                Err(error) => bail!("rollback pack rejected: {error}"),
            };
            if policy.safe_mode && !policy.pack_allowed(&inspection.manifest.id) {
                bail!(
                    "organization policy does not allow pack {}; rollback refused",
                    inspection.manifest.id
                );
            }
            if policy.safe_mode && policy.disable_commands && inspection.command_count > 0 {
                bail!("organization policy disables commands; rollback pack contains command-backed entries");
            }
            if policy.safe_mode && policy.disable_hotkeys && inspection.hotkey_count > 0 {
                bail!("organization policy disables hotkeys; rollback pack contains hotkeys");
            }
            if !allow_actions && (inspection.command_count > 0 || inspection.hotkey_count > 0) {
                bail!("refusing to reactivate command or hotkey actions by default; review the backup and pass --allow-actions");
            }
            let installed = install_local_pack(
                &backup,
                &inspection,
                true,
                true,
                signer.as_ref().map(|_| signers.as_path()),
            )?;
            println!(
                "rolled back {} to {} at {}{}",
                inspection.manifest.id,
                inspection.manifest.version,
                installed.display(),
                if signer.is_some() {
                    " (signature verified)"
                } else {
                    " (signature not verified)"
                }
            );
            super::pack_lock::refresh_default_lock();
            let _ = control_operation(wayexpand_core::DaemonOperation::Reload);
        }
        "install" => {
            let inspection = inspect_pack(&path)?;
            require_expected_pack_fingerprint(
                expected_fingerprint.as_deref(),
                &inspection.fingerprint,
                "pack contents",
            )?;
            let (installed, signer) =
                trust.install(&path, &inspection, replace, allow_downgrade, allow_actions)?;
            println!(
                "installed {} {} at {}{}",
                inspection.manifest.name,
                inspection.manifest.version,
                installed.display(),
                if signer.is_some() {
                    " (signature verified)"
                } else {
                    " (local pack; signature not verified)"
                }
            );
            println!("The pack is offline and editable. Run `wayexpand validate --fleet` to check the active library.");
            super::pack_lock::refresh_default_lock();
            let _ = control_operation(wayexpand_core::DaemonOperation::Reload);
        }
        "inspect" => {
            let inspection = inspect_pack(&path)?;
            if requested_json {
                let signatures_required = policy.safe_mode && policy.require_signed_packs;
                let override_refusal = pack_signers_override_refusal(policy, !policy_signers);
                let signer_file_error = if policy_signers && signatures_required {
                    wayexpand_core::trusted_signers_file(&signers).err()
                } else {
                    None
                };
                let signature = if !inspection.signed {
                    serde_json::json!({ "state": "unsigned" })
                } else if let Some(reason) = override_refusal.as_ref() {
                    serde_json::json!({ "state": "blocked_by_policy", "reason": reason })
                } else if let Some(error) = signer_file_error.as_ref() {
                    serde_json::json!({
                        "state": "untrusted_signer_file",
                        "reason": error.to_string()
                    })
                } else {
                    match wayexpand_core::verify_pack_signature(&path, &signers) {
                        Ok(signer) => serde_json::json!({
                            "state": "verified",
                            "signer": signer,
                            "signer_file": signers.display().to_string(),
                            "signer_file_source": if policy_signers { "configured" } else { "explicit" },
                        }),
                        Err(error) => serde_json::json!({
                            "state": "unverified",
                            "reason": error.to_string(),
                        }),
                    }
                };
                println!(
                    "{}",
                    serde_json::json!({
                        "manifest": inspection.manifest,
                        "path": match &hub_pack {
                            Some(_) => requested_path.display().to_string(),
                            None => path.display().to_string(),
                        },
                        "espanso_conversion": hub_pack.as_ref().map(super::espanso_hub::conversion_json),
                        "fingerprint": inspection.fingerprint,
                        "snippet_files": inspection.snippet_files,
                        "expansion_count": inspection.expansion_count,
                        "hotkey_count": inspection.hotkey_count,
                        "commands": inspection.command_count,
                        "required_capabilities": inspection.required_capabilities,
                        "expansions": inspection.expansions,
                        "hotkeys": inspection.hotkeys,
                        "signature": signature,
                        "install_policy": {
                            "safe_mode": policy.safe_mode,
                            "signature_required": signatures_required,
                            "pack_allowed": !policy.safe_mode || policy.pack_allowed(&inspection.manifest.id),
                            "commands_allowed": !policy.safe_mode || !policy.disable_commands,
                            "hotkeys_allowed": !policy.safe_mode || !policy.disable_hotkeys,
                            "explicit_action_consent_required": inspection.command_count > 0 || inspection.hotkey_count > 0,
                            "signer_override_refused": override_refusal,
                        },
                    })
                );
                return Ok(());
            }
            println!(
                "{} {}",
                inspection.manifest.name, inspection.manifest.version
            );
            println!("id: {}", inspection.manifest.id);
            println!("publisher: {}", inspection.manifest.publisher);
            println!(
                "license: {}",
                inspection
                    .manifest
                    .license
                    .as_deref()
                    .unwrap_or("unspecified")
            );
            println!(
                "attribution: {}",
                inspection
                    .manifest
                    .attribution
                    .as_deref()
                    .unwrap_or("unspecified")
            );
            if let Some(maintainer) = &inspection.manifest.maintainer {
                println!("maintainer: {maintainer}");
            }
            if !inspection.manifest.description.is_empty() {
                println!("description: {}", inspection.manifest.description);
            }
            if let Some(compatibility) = &inspection.manifest.compatibility {
                println!("shells: {}", compatibility.shells.join(", "));
                println!("platforms: {}", compatibility.platforms.join(", "));
                println!(
                    "tools: {}",
                    if compatibility.tools.is_empty() {
                        "none".to_owned()
                    } else {
                        compatibility.tools.join(", ")
                    }
                );
            }
            if let Some(risk) = &inspection.manifest.risk {
                println!("risk: {} — {}", risk.level, risk.summary);
            }
            if let Some(verification) = &inspection.manifest.verification {
                println!("verification cases: {}", verification.test_cases);
            }
            if let Some(review) = &inspection.manifest.review {
                println!(
                    "review record: {} on {} — {} (metadata; signature authenticates pack bytes)",
                    review.reviewed_by, review.reviewed_at, review.summary
                );
            } else {
                println!("review record: none");
            }
            if let Some(version) = &inspection.manifest.min_wayexpand_version {
                println!("requires WayExpand: {version} or newer");
            }
            println!("snippet files: {}", inspection.snippet_files);
            println!("expansions: {}", inspection.expansion_count);
            println!("hotkeys: {}", inspection.hotkey_count);
            println!(
                "commands: {} (disabled on import)",
                inspection.command_count
            );
            println!(
                "capabilities used: {}",
                if inspection.required_capabilities.is_empty() {
                    "none".to_owned()
                } else {
                    inspection.required_capabilities.join(", ")
                }
            );
            let signature = if !inspection.signed {
                "unsigned".to_owned()
            } else {
                match wayexpand_core::verify_pack_signature(&path, &signers) {
                    Ok(signer) => format!("valid, signed by {signer}"),
                    Err(error) => format!("present but not verified: {error}"),
                }
            };
            println!("signature: {signature}");
        }
        "verify" => {
            let signer = wayexpand_core::verify_pack_signature(&path, &signers)
                .map_err(|error| config_error(format!("pack signature: {error}")))?;
            println!("pack signature is valid; signed by {signer}");
        }
        "sign" => {
            let key =
                key.ok_or_else(|| usage_error("pack sign needs --key FILE (an SSH private key)"))?;
            wayexpand_core::sign_pack(&path, std::path::Path::new(&key))
                .map_err(|error| config_error(format!("could not sign pack: {error}")))?;
            println!(
                "signed {}",
                path.join(wayexpand_core::SIGNATURE_FILE).display()
            );
        }
        "import" => {
            let signer = check_signature()?;
            let (inspection, config, disabled_commands) = import_pack(&path)?;
            eprintln!(
                "pack {} {} imported{}; {} command action(s) disabled by default",
                inspection.manifest.name,
                inspection.manifest.version,
                signer
                    .map(|signer| format!(" (signed by {signer})"))
                    .unwrap_or_default(),
                disabled_commands
            );
            print!("{}", toml::to_string_pretty(&config)?);
        }
        _ => usage_bail!("{USAGE}"),
    }
    Ok(())
}

fn search_registered_pack_catalogs(query: &str, signers: &Path, json_output: bool) -> Result<()> {
    let libraries = super::library::registered_library_paths()?;
    if libraries.is_empty() {
        if json_output {
            println!(
                "{}",
                serde_json::json!({"query": query, "sources": [], "packs": []})
            );
        } else {
            println!("No shared catalogs are registered. Add one with `wayexpand library add <git-url>`. ");
        }
        return Ok(());
    }
    let (hubs, libraries): (Vec<_>, Vec<_>) = libraries
        .into_iter()
        .partition(|(_, path)| wayexpand_core::is_espanso_hub(path));
    if !json_output {
        println!(
            "Searching {} registered catalog(s); results are untrusted until reviewed:",
            libraries.len() + hubs.len()
        );
        for (name, catalog) in libraries {
            println!("\n{name}:");
            search_pack_catalog(&catalog, query, signers, false)?;
        }
        for (name, hub) in hubs {
            println!("\n{name}:");
            super::espanso_hub::search_hub(&name, &hub, query, false)?;
        }
        return Ok(());
    }
    let mut hub_packages = Vec::new();
    for (name, hub) in &hubs {
        hub_packages.extend(super::espanso_hub::search_hub(name, hub, query, true)?);
    }

    let normalized_query = query.trim().to_lowercase();
    let mut sources = Vec::new();
    let mut all_packs = Vec::new();
    let signature_check_started = std::time::Instant::now();
    let signature_check_limit = std::time::Duration::from_secs(30);
    for (name, catalog) in libraries {
        let scan = scan_pack_catalog(&catalog)?;
        let pack_root = scan.root.clone();
        let mut packs = Vec::new();
        for (path, inspection) in scan.packs {
            if !pack_matches_query(&inspection, &normalized_query) {
                continue;
            }
            let signature = if signature_check_started.elapsed() >= signature_check_limit {
                serde_json::json!({
                    "state": "unverified",
                    "reason": "catalog signature verification time budget reached"
                })
            } else {
                match wayexpand_core::verify_pack_signature(&path, signers) {
                    Ok(signer) => serde_json::json!({"state": "verified", "signer": signer}),
                    Err(wayexpand_core::PackError::Unsigned) => {
                        serde_json::json!({"state": "unsigned"})
                    }
                    Err(error) => {
                        serde_json::json!({"state": "unverified", "reason": error.to_string()})
                    }
                }
            };
            let relative_path = path.strip_prefix(&pack_root).unwrap_or(&path);
            let pack = serde_json::json!({
                "source": name.clone(),
                "id": inspection.manifest.id,
                "version": inspection.manifest.version,
                "name": inspection.manifest.name,
                "publisher": inspection.manifest.publisher,
                "description": inspection.manifest.description,
                "license": inspection.manifest.license,
                "attribution": inspection.manifest.attribution,
                "maintainer": inspection.manifest.maintainer,
                "compatibility": inspection.manifest.compatibility,
                "risk": inspection.manifest.risk,
                "review": inspection.manifest.review,
                "allowed_actions": inspection.manifest.allowed_actions,
                "signature": signature,
                "path": relative_path.display().to_string(),
                "required_capabilities": inspection.required_capabilities,
                "commands": inspection.command_count,
                "hotkeys": inspection.hotkey_count,
            });
            packs.push(pack.clone());
            all_packs.push(pack);
        }
        packs.sort_by(|left: &serde_json::Value, right: &serde_json::Value| {
            left["id"].as_str().cmp(&right["id"].as_str())
        });
        sources.push(serde_json::json!({
            "name": name,
            "invalid_candidates": scan.invalid,
            "packs": packs,
        }));
    }
    all_packs.sort_by(|left: &serde_json::Value, right: &serde_json::Value| {
        left["source"]
            .as_str()
            .cmp(&right["source"].as_str())
            .then_with(|| left["id"].as_str().cmp(&right["id"].as_str()))
    });
    println!(
        "{}",
        serde_json::json!({
            "query": query,
            "signers_file": signers.display().to_string(),
            "sources": sources,
            "packs": all_packs,
            "espanso_hub_packages": hub_packages,
        })
    );
    Ok(())
}

pub(crate) fn set_enabled_command(mut args: Args) -> Result<()> {
    let trigger = args
        .next()
        .ok_or_else(|| usage_error("usage: wayexpand set-enabled <trigger> <on|off> [config]"))?;
    let value = args
        .next()
        .ok_or_else(|| usage_error("usage: wayexpand set-enabled <trigger> <on|off> [config]"))?;
    let enabled = match value.as_str() {
        "on" | "true" | "1" => true,
        "off" | "false" | "0" => false,
        _ => usage_bail!("enabled state must be on or off, not {value:?}"),
    };
    let path = args
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    if args.next().is_some() {
        usage_bail!("usage: wayexpand set-enabled <trigger> <on|off> [config]");
    }
    let loaded = Config::load_versioned(&path).map_err(|error| config_load_error(&path, error))?;
    let Some(mut expansion) = loaded
        .config
        .expansion
        .iter()
        .find(|expansion| expansion.answers_to(&trigger))
        .cloned()
    else {
        bail!("no expansion found for trigger {trigger:?}");
    };
    expansion.enabled = enabled;
    Config::apply_mutation_if_revision_matches(
        &path,
        &loaded.revision,
        wayexpand_core::ConfigMutation::UpdateSnippet(expansion),
    )
    .map_err(|error| {
        config_error(format!(
            "could not save configuration: {}",
            error.safe_summary()
        ))
    })?;
    println!(
        "{} {}",
        if enabled { "enabled" } else { "disabled" },
        trigger
    );
    Ok(())
}

pub(crate) fn set_mode_command(mut args: Args) -> Result<()> {
    let trigger = args.next().ok_or_else(|| {
        usage_error("usage: wayexpand set-mode <trigger> <immediate|word-boundary|regex> [config]")
    })?;
    let value = args.next().ok_or_else(|| {
        usage_error("usage: wayexpand set-mode <trigger> <immediate|word-boundary|regex> [config]")
    })?;
    let mode = match value.as_str() {
        "immediate" => MatchMode::Immediate,
        "word-boundary" => MatchMode::WordBoundary,
        "regex" => MatchMode::Regex,
        _ => usage_bail!("match mode must be immediate, word-boundary or regex, not {value:?}"),
    };
    let path = args
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    if args.next().is_some() {
        usage_bail!("usage: wayexpand set-mode <trigger> <immediate|word-boundary|regex> [config]");
    }
    let loaded = Config::load_versioned(&path).map_err(|error| config_load_error(&path, error))?;
    let Some(mut expansion) = loaded
        .config
        .expansion
        .iter()
        .find(|expansion| expansion.answers_to(&trigger))
        .cloned()
    else {
        bail!("no expansion found for trigger {trigger:?}");
    };
    expansion.match_mode = mode;
    Config::apply_mutation_if_revision_matches(
        &path,
        &loaded.revision,
        wayexpand_core::ConfigMutation::UpdateSnippet(expansion),
    )
    .map_err(|error| {
        config_error(format!(
            "could not save configuration: {}",
            error.safe_summary()
        ))
    })?;
    println!("{} {}", value, trigger);
    Ok(())
}

pub(crate) fn backup_command(mut args: Args) -> Result<()> {
    let source = args
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    let destination = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| default_backup_destination(&source));
    if args.next().is_some() {
        usage_bail!("usage: wayexpand backup [config] [destination]");
    }
    create_backup(&source, &destination)?;
    println!("created configuration backup {}", destination.display());
    Ok(())
}

pub(crate) fn edit_command(mut args: Args) -> Result<()> {
    let config = args.next();
    if args.next().is_some() {
        usage_bail!("usage: wayexpand edit [config]");
    }
    let mut editor = Command::new("wayexpand-gui");
    if let Some(config) = config {
        editor.arg(config);
    }
    editor
        .spawn()
        .context("could not start wayexpand-gui; install the GUI package or run wayexpand-ui")?;
    Ok(())
}

pub(crate) fn fleet_command(mut args: Args) -> Result<()> {
    match args.next().as_deref() {
        Some("status") => {
            let mut rest: Vec<String> = args.collect();
            let requested_json = take_json_flag(&mut rest);
            if !rest.is_empty() {
                usage_bail!("usage: wayexpand fleet status [--json]");
            }
            let path = default_config_path();
            let loaded =
                Config::load_read_only(&path).map_err(|error| config_load_error(&path, error))?;
            let base_source = loaded.source().to_owned();
            let base = loaded.config;
            let policy = load_policy()?;
            let fleet = FleetConfig::load_standard_with_base_source_and_policy(
                base,
                &base_source,
                &policy,
                wayexpand_core::LibraryLoadMode::Inspect,
            )
            .map_err(|error| {
                config_error(format!(
                    "fleet configuration invalid: {}",
                    error.safe_summary()
                ))
            })?;
            for violation in &fleet.policy_violations {
                eprintln!("policy warning: {violation}");
            }
            if requested_json {
                println!(
                    "{}",
                    serde_json::json!({
                        "active": true,
                        "files_loaded": fleet.stats.total_files_loaded,
                        "expansion_count": fleet.stats.total_expansions,
                        "hotkey_count": fleet.stats.total_hotkeys,
                        "layers": fleet.stats.layers_applied,
                        "effective_settings": fleet.effective_settings_sources.iter().map(|(name, source)| serde_json::json!({
                            "name": name,
                            "source": source,
                        })).collect::<Vec<_>>(),
                        "policy_violations": fleet.policy_violations,
                        "organization_policy": crate::doctor::policy::effective_policy_report(&policy),
                        "expansions": fleet.config.expansion.iter().map(|expansion| serde_json::json!({
                            "trigger": expansion.trigger,
                            "source": fleet.trigger_source(&expansion.trigger),
                        })).collect::<Vec<_>>(),
                        "hotkeys": fleet.config.hotkey.iter().map(|hotkey| serde_json::json!({
                            "chord": hotkey.chord,
                            "source": fleet.hotkeys_source.get(&hotkey.chord),
                        })).collect::<Vec<_>>(),
                    })
                );
            } else {
                println!("Fleet configuration: active");
                println!("Files loaded: {}", fleet.stats.total_files_loaded);
                println!("Expansions: {}", fleet.stats.total_expansions);
                println!("Hotkeys: {}", fleet.stats.total_hotkeys);
                println!(
                    "Organization policy mode: {}",
                    if policy.safe_mode {
                        "enforcement"
                    } else {
                        "AUDIT ONLY"
                    }
                );
                if !policy.safe_mode {
                    println!("  Configured expansion restrictions are warnings only; use `wayexpand policy inspect` for effective values.");
                }
                for violation in &fleet.policy_violations {
                    println!("Policy violation: {violation}");
                }
                for (name, source) in &fleet.effective_settings_sources {
                    println!("Setting {name}: {} ({})", source.layer, source.file);
                }
                for layer in fleet.stats.layers_applied {
                    println!("Layer: {layer}");
                }
            }
        }
        _ => usage_bail!("usage: wayexpand fleet status"),
    };
    Ok(())
}

/// `wayexpand stats`: local usage statistics, never sent anywhere.
pub(crate) fn stats_command(args: Args) -> Result<()> {
    const USAGE: &str = "usage: wayexpand stats [--json] [--days N] [--clear] [config]";
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    let clear = match rest.iter().position(|arg| arg == "--clear") {
        Some(index) => {
            rest.remove(index);
            true
        }
        None => false,
    };
    let days = match take_option(&mut rest, "--days")? {
        Some(value) => value
            .parse::<u64>()
            .ok()
            .filter(|days| (1..=3650).contains(days))
            .ok_or_else(|| usage_error("--days must be a number from 1 to 3650"))?,
        None => 30,
    };
    if rest.len() > 1 {
        usage_bail!("{USAGE}");
    }
    let path = rest
        .into_iter()
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    let stats_path = wayexpand_core::usage_stats_path(&path);
    if clear {
        let daemon_result = wayexpand_core::DaemonClient::from_environment().and_then(|client| {
            client.execute(wayexpand_core::DaemonOperation::ClearUsageStats {
                path: stats_path.clone(),
            })
        });
        match daemon_result {
            Ok(response) => {
                if response.contains("does not match daemon configuration")
                    || response.starts_with("unknown command")
                {
                    // This CLI invocation targets a different library from
                    // the running daemon, or the daemon predates stats-clear;
                    // clear the requested file directly under its lock below.
                } else {
                    if response.starts_with("error=policy\n") {
                        return Err(config_error(
                            response
                                .lines()
                                .find_map(|line| line.strip_prefix("message="))
                                .unwrap_or("usage-stat clearing denied by policy")
                                .to_string(),
                        ));
                    }
                    if response.starts_with("could not clear") || response.contains("unavailable") {
                        return Err(config_error(response.trim().to_string()));
                    }
                    println!("{}", response.trim());
                    return Ok(());
                }
            }
            Err(wayexpand_core::DaemonClientError::Connect { source, .. })
                if matches!(
                    source.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) => {}
            Err(wayexpand_core::DaemonClientError::SocketPathMissing) => {}
            Err(error) => return Err(daemon_error(error.to_string())),
        }
        match wayexpand_core::UsageStats::clear(&stats_path) {
            Ok(true) => println!("local usage statistics cleared"),
            Ok(false) => println!("no local usage statistics to clear"),
            Err(error) => {
                return Err(config_error(format!(
                    "could not clear {}: {error}",
                    stats_path.display()
                )))
            }
        }
        return Ok(());
    }
    // Snippets from packs, `snippets.d` and organization layers are counted
    // too, so report against the library the daemon serves.
    let config = crate::errors::load_effective_config(&path)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let stats = wayexpand_core::UsageStats::load(&stats_path).map_err(|error| {
        config_error(format!(
            "could not load usage statistics at {}: {error}; the file was preserved. Use `wayexpand stats --clear` only if you intend to discard it",
            stats_path.display()
        ))
    })?;
    let report = stats.report(&config, now, days);
    if requested_json {
        println!(
            "{}",
            serde_json::json!({
                "recording": config.settings.usage_stats,
                "file": stats_path,
                "report": report,
            })
        );
        return Ok(());
    }
    if !config.settings.usage_stats {
        println!("Usage recording is off (settings.usage_stats = false).");
    }
    println!(
        "Last {days} {}: {} {}",
        if days == 1 { "day" } else { "days" },
        report.expansions,
        if report.expansions == 1 {
            "expansion"
        } else {
            "expansions"
        }
    );
    println!(
        "Keystrokes avoided (all time): {}",
        report.keystrokes_avoided
    );
    if !report.top.is_empty() {
        println!("\nMost used:");
        for line in &report.top {
            println!("  {:<24} {}", line.trigger, line.count);
        }
    }
    if !report.unused_90_days.is_empty() {
        println!(
            "\n{} snippet(s) not used in 90 days: {}",
            report.unused_90_days.len(),
            report.unused_90_days.join(", ")
        );
    }
    if !report.trigger_risks.is_empty() {
        println!("\n{} trigger warning(s):", report.trigger_risks.len());
        for risk in &report.trigger_risks {
            println!("  {} — {}", risk.trigger, risk.reason);
        }
    }
    if !report.duplicate_content.is_empty() {
        println!(
            "\n{} groups of identical static content:",
            report.duplicate_content.len()
        );
        for triggers in &report.duplicate_content {
            println!("  {}", triggers.join(", "));
        }
    }
    println!(
        "\nStored locally in {}; nothing leaves this machine.",
        stats_path.display()
    );
    Ok(())
}

/// `wayexpand sync`: optional Git synchronization of the library.
pub(crate) fn sync_command(args: Args) -> Result<()> {
    const USAGE: &str = "usage: wayexpand sync [init [--remote URL]|status] [--json] [--allow-executable --approved-revision FULL_COMMIT] [config]";
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    let remote = take_option(&mut rest, "--remote")?;
    let allow_executable = crate::args::take_flag(&mut rest, "--allow-executable");
    let approved_revision = take_option(&mut rest, "--approved-revision")?;
    if approved_revision.is_some() && !allow_executable {
        usage_bail!("--approved-revision requires --allow-executable; {USAGE}");
    }
    let action = match rest.first().map(String::as_str) {
        Some("init") | Some("status") => rest.remove(0),
        _ => "now".to_owned(),
    };
    if rest.len() > 1 || (remote.is_some() && action != "init") {
        usage_bail!("{USAGE}");
    }
    let path = rest
        .into_iter()
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    match action.as_str() {
        "init" => {
            let directory = crate::sync::init(&path, remote.as_deref())
                .map_err(|error| config_error(format!("{error:#}")))?;
            if requested_json {
                println!("{}", serde_json::json!({ "initialized": directory }));
            } else {
                println!(
                    "snippet library tracked with Git in {}",
                    directory.display()
                );
            }
        }
        "status" => {
            let status =
                crate::sync::status(&path).map_err(|error| config_error(format!("{error:#}")))?;
            if requested_json {
                println!("{}", serde_json::json!({ "status": status }));
            } else {
                println!("{status}");
            }
        }
        _ => {
            let report = crate::sync::sync_with_policy(
                &path,
                allow_executable,
                approved_revision.as_deref(),
            )
            .map_err(|error| config_error(format!("{error:#}")))?;
            // A running daemon picks up the merged library (it validates
            // before switching, so a bad library never replaces a good one).
            let _ = control_operation(wayexpand_core::DaemonOperation::Reload);
            if requested_json {
                println!(
                    "{}",
                    serde_json::json!({
                        "directory": report.directory,
                        "committed": report.committed,
                        "pulled": report.pulled,
                        "pushed": report.pushed,
                        "newer_local_commits": report.newer_local_commits,
                        "upstream_recorded": report.upstream_recorded,
                        "remote": report.remote,
                    })
                );
            } else {
                println!(
                    "library synchronized: {}{}{}",
                    if report.committed {
                        "committed local changes; "
                    } else {
                        "no local changes; "
                    },
                    if report.pulled {
                        "pulled remote changes; "
                    } else {
                        ""
                    },
                    match (&report.remote, report.pushed) {
                        (Some(remote), true) => format!("pushed to origin ({remote})"),
                        _ => "no remote configured".to_owned(),
                    }
                );
                if report.pushed && !report.upstream_recorded {
                    println!(
                        "the push succeeded, but the branch's upstream could not be saved in the \
                         Git configuration"
                    );
                }
                if report.newer_local_commits {
                    println!(
                        "the library gained commits during the sync; run it again to push them"
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod pack_policy_tests {
    use super::{pack_signers_override_refusal, require_expected_pack_fingerprint};

    #[test]
    fn required_pack_signatures_refuse_a_user_chosen_signers_file() {
        let mut policy = wayexpand_core::OrganizationPolicy {
            safe_mode: true,
            require_signed_packs: true,
            ..Default::default()
        };
        assert!(pack_signers_override_refusal(&policy, true).is_some());
        assert!(pack_signers_override_refusal(&policy, false).is_none());
        // Without the requirement, an explicit signers file is the user's
        // own verification choice.
        policy.require_signed_packs = false;
        assert!(pack_signers_override_refusal(&policy, true).is_none());
        policy.require_signed_packs = true;
        policy.safe_mode = false;
        assert!(pack_signers_override_refusal(&policy, true).is_none());
    }

    #[test]
    fn expected_pack_fingerprint_rejects_content_changed_after_review() {
        let fingerprint = "a".repeat(64);
        assert!(require_expected_pack_fingerprint(
            Some(&fingerprint),
            &fingerprint,
            "rollback backup"
        )
        .is_ok());
        let changed = "b".repeat(64);
        let error =
            require_expected_pack_fingerprint(Some(&fingerprint), &changed, "rollback backup")
                .unwrap_err()
                .to_string();
        assert!(error.contains("changed since review"));
        assert!(require_expected_pack_fingerprint(None, &changed, "pack contents").is_ok());
    }
}

#[cfg(test)]
mod pack_install_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn pack_diff_json_reports_stable_identity_and_empty_changes() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/networking");
        let report = pack_diff_report(&path, &path).unwrap();
        assert_eq!(report["command"], "pack diff");
        assert_eq!(report["ok"], true);
        assert_eq!(report["changed"], false);
        assert_eq!(report["from"]["fingerprint"], report["to"]["fingerprint"]);
        assert!(report["changed_files"].as_array().unwrap().is_empty());
    }

    #[test]
    fn pack_diff_json_reports_nested_fixture_changes() {
        let root = temp_dir("pack-diff-json");
        let old = root.join("old");
        let new = root.join("new");
        make_pack(&old, "1.0.0");
        make_pack(&new, "1.1.0");
        std::fs::write(
            new.join("snippets/main.toml"),
            "[[expansion]]\ntrigger=\";;local-pack-test\"\nreplacement=\"updated\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(new.join("examples/nested")).unwrap();
        std::fs::write(new.join("examples/nested/generated.txt"), "fixture output").unwrap();
        let report = pack_diff_report(&old, &new).unwrap();
        assert_eq!(report["changed"], true);
        let changed = report["changed_files"].as_array().unwrap();
        assert!(changed
            .iter()
            .any(|file| { file["path"] == "snippets/main.toml" && file["change"] == "modified" }));
        assert!(changed.iter().any(|file| {
            file["path"] == "examples/nested/generated.txt" && file["change"] == "added"
        }));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pack_removal_rejects_ids_that_name_the_pack_directory_or_its_parent() {
        // `remove_dir_all` on `<packs>/..` would delete the parent directory.
        for id in ["..", ".", ".install-x.lock", ""] {
            assert!(ensure_pack_id(id).is_err(), "{id:?} must be rejected");
            assert!(
                remove_installed_pack(id).is_err(),
                "{id:?} must be rejected"
            );
        }
        assert!(ensure_pack_id("sample.local").is_ok());
    }

    fn temp_dir(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("wayexpand-{label}-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn make_pack(path: &Path, version: &str) -> wayexpand_core::PackInspection {
        std::fs::create_dir_all(path.join("snippets")).unwrap();
        std::fs::write(
            path.join("wayexpand-pack.toml"),
            format!(
                "format_version=1\nid=\"sample.local\"\nversion=\"{version}\"\nname=\"Local sample\"\npublisher=\"Test\"\n\n[review]\nreviewed_by=\"Test\"\nreviewed_at=\"2026-10-27\"\nsummary=\"Insert-only test content\"\n"
            ),
        )
        .unwrap();
        std::fs::write(
            path.join("snippets/main.toml"),
            "[[expansion]]\ntrigger=\";;local-pack-test\"\nreplacement=\"offline\"\n",
        )
        .unwrap();
        inspect_pack(path).unwrap()
    }

    #[test]
    fn installing_a_pack_preserves_signed_examples_and_test_fixtures() {
        let base = temp_dir("pack-review-fixtures");
        let source = base.join("source");
        let root = base.join("user/packs");
        let _ = make_pack(&source, "1.0.0");
        let manifest = std::fs::read_to_string(source.join("wayexpand-pack.toml")).unwrap();
        std::fs::write(
            source.join("wayexpand-pack.toml"),
            format!("{manifest}\n[verification]\ntest_cases = \"tests/cases.toml\"\n"),
        )
        .unwrap();
        std::fs::create_dir_all(source.join("examples/nested")).unwrap();
        std::fs::create_dir_all(source.join("tests")).unwrap();
        std::fs::write(
            source.join("examples/nested/generated.txt"),
            "expected output",
        )
        .unwrap();
        std::fs::write(source.join("tests/cases.toml"), "fixture cases").unwrap();
        let inspection = inspect_pack(&source).unwrap();

        let installed = install_local_pack_at(
            &source,
            &inspection,
            false,
            false,
            None,
            &root,
            &PASS,
            &PackFsOps::REAL,
        )
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(installed.join("examples/nested/generated.txt")).unwrap(),
            "expected output"
        );
        assert_eq!(
            std::fs::read_to_string(installed.join("tests/cases.toml")).unwrap(),
            "fixture cases"
        );
        assert_eq!(
            inspect_pack(&installed).unwrap().fingerprint,
            inspection.fingerprint
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn local_catalog_search_matches_metadata_and_capability_names_case_insensitively() {
        let base = temp_dir("pack-catalog-search");
        let pack_dir = base.join("kubernetes");
        let inspection = make_pack(&pack_dir, "1.2.3");
        assert!(pack_matches_query(&inspection, "LOCAL SAMPLE"));
        assert!(pack_matches_query(&inspection, "test"));
        assert!(pack_matches_query(&inspection, "1.2.3"));
        assert!(!pack_matches_query(&inspection, "docker"));
        assert!(pack_matches_query(&inspection, "  "));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn local_catalog_search_rejects_a_symlinked_catalog_root() {
        let base = temp_dir("pack-catalog-symlink");
        let actual = base.join("actual");
        std::fs::create_dir(&actual).unwrap();
        let alias = base.join("alias");
        std::os::unix::fs::symlink(&actual, &alias).unwrap();
        assert!(search_pack_catalog(&alias, "", &base.join("signers"), true).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn installation_refuses_pack_content_changed_after_review() {
        let base = temp_dir("pack-review-fingerprint");
        let source = base.join("source");
        let root = base.join("packs");
        let reviewed = make_pack(&source, "1.0.0");
        assert_eq!(reviewed.fingerprint.len(), 64);
        std::fs::write(
            source.join("snippets/main.toml"),
            "[[expansion]]\ntrigger=\";;local-pack-test\"\nreplacement=\"changed after review\"\n",
        )
        .unwrap();
        assert!(install_local_pack_at(
            &source,
            &reviewed,
            false,
            false,
            None,
            &root,
            &PASS,
            &PackFsOps::REAL
        )
        .is_err());
        assert!(!root.join("sample.local").exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn local_pack_install_validates_versions_and_keeps_replacement_backup() {
        let base = temp_dir("pack-install");
        let source_v1 = base.join("source-v1");
        let source_v2 = base.join("source-v2");
        let root = base.join("packs");
        let first = make_pack(&source_v1, "1.0.0");
        let first_path = install_local_pack_at(
            &source_v1,
            &first,
            false,
            false,
            None,
            &root,
            &PASS,
            &PackFsOps::REAL,
        )
        .unwrap();
        assert_eq!(inspect_pack(&first_path).unwrap().manifest.version, "1.0.0");
        assert!(install_local_pack_at(
            &source_v1,
            &first,
            false,
            false,
            None,
            &root,
            &PASS,
            &PackFsOps::REAL
        )
        .is_err());

        let second = make_pack(&source_v2, "1.1.0");
        let second_path = install_local_pack_at(
            &source_v2,
            &second,
            true,
            false,
            None,
            &root,
            &PASS,
            &PackFsOps::REAL,
        )
        .unwrap();
        assert_eq!(
            inspect_pack(&second_path).unwrap().manifest.version,
            "1.1.0"
        );
        let backups = base.join("wayexpand-pack-backups");
        assert!(std::fs::read_dir(backups).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("sample.local-1.0.0-")
        }));
        assert!(install_local_pack_at(
            &source_v1,
            &first,
            true,
            false,
            None,
            &root,
            &PASS,
            &PackFsOps::REAL
        )
        .is_err());
        let backup = latest_pack_backup(&root.join("sample.local")).unwrap();
        assert_eq!(inspect_pack(backup).unwrap().manifest.version, "1.0.0");
        let restored = install_local_pack_at(
            &source_v1,
            &first,
            true,
            true,
            None,
            &root,
            &PASS,
            &PackFsOps::REAL,
        )
        .unwrap();
        assert_eq!(inspect_pack(restored).unwrap().manifest.version, "1.0.0");
        std::fs::remove_dir_all(base).unwrap();
    }

    const PASS: PackLibraryChecks<'static> = PackLibraryChecks {
        candidate: &|_| Ok(()),
        activated: &|| Ok(()),
    };

    /// Which rename the injected filesystem fails, and side effects.
    #[derive(Clone, Copy, PartialEq)]
    enum Inject {
        Nothing,
        Backup,
        Activation,
        Deactivation,
        Restore,
        Sync,
        /// Something appears at the pack path right after deactivation.
        OccupyAfterDeactivation,
    }

    thread_local! {
        static INJECT: std::cell::Cell<Inject> = const { std::cell::Cell::new(Inject::Nothing) };
    }

    fn injected_rename(from: &Path, to: &Path) -> std::io::Result<()> {
        let (from_s, to_s) = (from.to_string_lossy(), to.to_string_lossy());
        let fail = match INJECT.with(std::cell::Cell::get) {
            Inject::Backup => {
                to_s.contains("wayexpand-pack-backups") && !to_s.contains("-rejected-")
            }
            Inject::Activation => from_s.contains(".wayexpand-pack-staging"),
            Inject::Deactivation => to_s.contains("-rejected-"),
            Inject::Restore => from_s.contains("wayexpand-pack-backups"),
            _ => false,
        };
        if fail {
            return Err(std::io::Error::other("injected rename failure"));
        }
        std::fs::rename(from, to)?;
        if INJECT.with(std::cell::Cell::get) == Inject::OccupyAfterDeactivation
            && to_s.contains("-rejected-")
        {
            std::fs::create_dir(from)?;
        }
        Ok(())
    }

    fn injected_sync(path: &Path) -> Result<()> {
        if INJECT.with(std::cell::Cell::get) == Inject::Sync {
            return Err(config_error("injected sync failure"));
        }
        sync_directory(path)
    }

    const INJECTED: PackFsOps = PackFsOps {
        rename: injected_rename,
        sync: injected_sync,
    };

    fn installed_version(root: &Path) -> Option<String> {
        inspect_pack(root.join("sample.local"))
            .ok()
            .map(|inspection| inspection.manifest.version)
    }

    fn backups(base: &Path) -> Vec<String> {
        std::fs::read_dir(base.join("wayexpand-pack-backups"))
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// v1 installed, v2 staged: the fixture every rollback test starts from.
    fn installed_v1(name: &str) -> (PathBuf, PathBuf, PathBuf, wayexpand_core::PackInspection) {
        INJECT.with(|inject| inject.set(Inject::Nothing));
        let base = temp_dir(name);
        let root = base.join("packs");
        let first = make_pack(&base.join("source-v1"), "1.0.0");
        install_local_pack_at(
            &base.join("source-v1"),
            &first,
            false,
            false,
            None,
            &root,
            &PASS,
            &PackFsOps::REAL,
        )
        .unwrap();
        let source_v2 = base.join("source-v2");
        let second = make_pack(&source_v2, "1.1.0");
        (base, root, source_v2, second)
    }

    /// WX-1228-03: the library a pack would produce is validated before the
    /// pack is activated, against the staged copy, so a pack that breaks it
    /// is never visible: nothing is renamed and v1 stays live.
    #[test]
    fn a_pack_that_breaks_the_library_is_never_activated() {
        let (base, root, source_v2, second) = installed_v1("pack-candidate-rejected");
        let checked = std::cell::RefCell::new(None);
        let checks = PackLibraryChecks {
            candidate: &|staged| {
                *checked.borrow_mut() = Some(staged.to_path_buf());
                Err(config_error("duplicate trigger"))
            },
            activated: &|| panic!("the pack must not be activated"),
        };
        let error = install_local_pack_at(
            &source_v2,
            &second,
            true,
            false,
            None,
            &root,
            &checks,
            &PackFsOps::REAL,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("was not installed"),
            "{error:#}"
        );
        let checked = checked.borrow().clone().unwrap();
        assert!(
            checked
                .to_string_lossy()
                .contains(".wayexpand-pack-staging"),
            "{checked:?}"
        );
        assert_eq!(installed_version(&root).as_deref(), Some("1.0.0"));
        assert!(backups(&base).is_empty(), "{:?}", backups(&base));
        std::fs::remove_dir_all(base).unwrap();
    }

    /// A layer that changed while the pack was activated fails the check
    /// after activation; v1 is restored, and only then is the rejected copy
    /// deleted.
    #[test]
    fn a_failed_check_after_activation_restores_the_previous_version() {
        let (base, root, source_v2, second) = installed_v1("pack-activated-rejected");
        let checks = PackLibraryChecks {
            candidate: &|_| Ok(()),
            activated: &|| Err(config_error("duplicate trigger")),
        };
        let error = install_local_pack_at(
            &source_v2, &second, true, false, None, &root, &checks, &INJECTED,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("previous state was restored"),
            "{error:#}"
        );
        assert_eq!(installed_version(&root).as_deref(), Some("1.0.0"));
        assert!(backups(&base).is_empty(), "{:?}", backups(&base));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_failure_to_set_the_previous_version_aside_changes_nothing() {
        let (base, root, source_v2, second) = installed_v1("pack-backup-fails");
        INJECT.with(|inject| inject.set(Inject::Backup));
        let error = install_local_pack_at(
            &source_v2, &second, true, false, None, &root, &PASS, &INJECTED,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("could not set the previous version aside"),
            "{error:#}"
        );
        assert_eq!(installed_version(&root).as_deref(), Some("1.0.0"));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_failed_activation_puts_the_previous_version_back() {
        let (base, root, source_v2, second) = installed_v1("pack-activation-fails");
        INJECT.with(|inject| inject.set(Inject::Activation));
        let error = install_local_pack_at(
            &source_v2, &second, true, false, None, &root, &PASS, &INJECTED,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("previous state is unchanged"),
            "{error:#}"
        );
        assert_eq!(installed_version(&root).as_deref(), Some("1.0.0"));
        std::fs::remove_dir_all(base).unwrap();
    }

    /// Restoring the previous version fails: the error says where it is,
    /// and neither it nor the rejected copy is deleted.
    #[test]
    fn a_failed_restore_keeps_both_versions_and_says_where() {
        let (base, root, source_v2, second) = installed_v1("pack-restore-fails");
        INJECT.with(|inject| inject.set(Inject::Restore));
        let checks = PackLibraryChecks {
            candidate: &|_| Ok(()),
            activated: &|| Err(config_error("duplicate trigger")),
        };
        let error = install_local_pack_at(
            &source_v2, &second, true, false, None, &root, &checks, &INJECTED,
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("could not be restored"), "{message}");
        assert!(message.contains("by hand"), "{message}");
        let kept = backups(&base);
        assert!(kept.iter().any(|name| name.contains("-1.0.0-")), "{kept:?}");
        assert!(
            kept.iter().any(|name| name.contains("-rejected-")),
            "{kept:?}"
        );
        assert_eq!(installed_version(&root), None);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_pack_that_cannot_be_deactivated_is_reported_with_recovery_steps() {
        let (base, root, source_v2, second) = installed_v1("pack-deactivation-fails");
        INJECT.with(|inject| inject.set(Inject::Deactivation));
        let checks = PackLibraryChecks {
            candidate: &|_| Ok(()),
            activated: &|| Err(config_error("duplicate trigger")),
        };
        let error = install_local_pack_at(
            &source_v2, &second, true, false, None, &root, &checks, &INJECTED,
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("could not be deactivated"), "{message}");
        assert!(message.contains("move"), "{message}");
        assert!(backups(&base).iter().any(|name| name.contains("-1.0.0-")));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn an_unsynced_activation_is_reported_as_uncertain() {
        let (base, root, source_v2, second) = installed_v1("pack-sync-fails");
        INJECT.with(|inject| inject.set(Inject::Sync));
        let error = install_local_pack_at(
            &source_v2, &second, true, false, None, &root, &PASS, &INJECTED,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("could not be synced"),
            "{error:#}"
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    /// Something appears at the pack path during the rollback: nothing
    /// replaces it, and the previous version is kept for a manual restore.
    #[test]
    fn a_concurrent_change_during_rollback_is_not_overwritten() {
        let (base, root, source_v2, second) = installed_v1("pack-rollback-race");
        INJECT.with(|inject| inject.set(Inject::OccupyAfterDeactivation));
        let checks = PackLibraryChecks {
            candidate: &|_| Ok(()),
            activated: &|| Err(config_error("duplicate trigger")),
        };
        let error = install_local_pack_at(
            &source_v2, &second, true, false, None, &root, &checks, &INJECTED,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("something else now occupies"),
            "{error:#}"
        );
        assert!(root.join("sample.local").is_dir());
        assert!(backups(&base).iter().any(|name| name.contains("-1.0.0-")));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn pack_diff_checks_identity_and_reads_candidate_snippets() {
        let base = temp_dir("pack-diff");
        let installed = base.join("installed");
        let candidate = base.join("candidate");
        make_pack(&installed, "1.0.0");
        make_pack(&candidate, "1.1.0");
        std::fs::write(
            candidate.join("snippets/main.toml"),
            "[[expansion]]\ntrigger=\";;local-pack-test\"\nreplacement=\"updated\"\n",
        )
        .unwrap();
        assert!(print_pack_diff(&installed, &candidate).is_ok());

        let other = base.join("other");
        make_pack(&other, "1.1.0");
        std::fs::write(
            other.join("wayexpand-pack.toml"),
            std::fs::read_to_string(other.join("wayexpand-pack.toml"))
                .unwrap()
                .replace("sample.local", "other.local"),
        )
        .unwrap();
        assert!(print_pack_diff(&installed, &other).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn rollback_selects_by_creation_time_not_semver_text() {
        let base = temp_dir("pack-backup-order");
        let packs = base.join("packs");
        let target = packs.join("sample.local");
        let backups = base.join("wayexpand-pack-backups");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir(&backups).unwrap();
        std::fs::set_permissions(&backups, std::fs::Permissions::from_mode(0o700)).unwrap();
        let older = backups.join("sample.local-99.0.0-100");
        let newer = backups.join("sample.local-1.0.0-200");
        std::fs::create_dir(&older).unwrap();
        std::fs::create_dir(&newer).unwrap();
        assert_eq!(latest_pack_backup(&target).unwrap(), newer);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn local_pack_install_refuses_a_symlinked_install_root() {
        use std::os::unix::fs::symlink;

        let base = temp_dir("pack-symlink");
        let source = base.join("source");
        let outside = base.join("outside");
        let root = base.join("packs");
        let inspection = make_pack(&source, "1.0.0");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, &root).unwrap();
        assert!(install_local_pack_at(
            &source,
            &inspection,
            false,
            false,
            None,
            &root,
            &PASS,
            &PackFsOps::REAL
        )
        .is_err());
        std::fs::remove_dir_all(base).unwrap();
    }
}

/// `wayexpand group list [--json] [config]` and
/// `wayexpand group enable|disable|toggle NAME [config]`.
pub(crate) fn group_command(mut args: Args) -> Result<()> {
    const USAGE: &str =
        "usage: wayexpand group list [--json] [config] | group enable|disable|toggle <name> [config]";
    let action = args.next().ok_or_else(|| usage_error(USAGE))?;
    let mut rest: Vec<String> = args.collect();
    if action == "list" {
        let json = take_json_flag(&mut rest);
        if rest.len() > 1 {
            usage_bail!("{USAGE}");
        }
        let path = rest
            .pop()
            .map(crate::args::config_path_arg)
            .transpose()?
            .unwrap_or_else(default_config_path);
        let config = Config::load_read_only(&path)
            .map_err(|error| config_load_error(&path, error))?
            .config;
        let mut groups: Vec<(String, usize, bool)> = config
            .groups()
            .into_iter()
            .map(|(name, count)| {
                let enabled = config.group_enabled(&name);
                (name, count, enabled)
            })
            .collect();
        // A switched-off group with no snippets left still matters: it
        // would switch off snippets added to it later.
        for name in &config.settings.disabled_groups {
            if !groups.iter().any(|(group, _, _)| group == name) {
                groups.push((name.clone(), 0, false));
            }
        }
        if json {
            let groups: Vec<_> = groups
                .iter()
                .map(|(name, count, enabled)| {
                    serde_json::json!({ "name": name, "snippets": count, "enabled": enabled })
                })
                .collect();
            println!(
                "{}",
                serde_json::json!({ "schema": 1, "config": path.display().to_string(), "groups": groups })
            );
        } else if groups.is_empty() {
            println!("No snippet groups. Give snippets a group with `group = \"NAME\"`.");
        } else {
            for (name, count, enabled) in &groups {
                let noun = if *count == 1 { "snippet" } else { "snippets" };
                println!(
                    "{:<4} {name} ({count} {noun})",
                    if *enabled { "on" } else { "off" }
                );
            }
        }
        return Ok(());
    }
    let wanted = match action.as_str() {
        "enable" => Some(true),
        "disable" => Some(false),
        "toggle" => None,
        _ => usage_bail!("{USAGE}"),
    };
    if rest.is_empty() || rest.len() > 2 {
        usage_bail!("{USAGE}");
    }
    let name = rest.remove(0);
    let path = rest
        .pop()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    let loaded = Config::load_versioned(&path).map_err(|error| config_load_error(&path, error))?;
    let config = &loaded.config;
    let known = config.groups().iter().any(|(group, _)| *group == name)
        || config.settings.disabled_groups.contains(&name);
    if !known {
        bail!("no snippet is in group {name:?} (see `wayexpand group list`)");
    }
    let enable = wanted.unwrap_or(!config.group_enabled(&name));
    if config.group_enabled(&name) == enable {
        println!(
            "group {name} is already {}",
            if enable { "on" } else { "off" }
        );
        return Ok(());
    }
    let mut disabled = config.settings.disabled_groups.clone();
    disabled.retain(|group| *group != name);
    if !enable {
        disabled.push(name.clone());
    }
    let mutation = if disabled.is_empty() {
        wayexpand_core::ConfigMutation::InheritSetting {
            key: wayexpand_core::SettingKey::DisabledGroups,
        }
    } else {
        wayexpand_core::ConfigMutation::SetSetting {
            key: wayexpand_core::SettingKey::DisabledGroups,
            value: toml::Value::Array(disabled.into_iter().map(toml::Value::String).collect()),
        }
    };
    Config::apply_mutation_if_revision_matches(&path, &loaded.revision, mutation).map_err(
        |error| {
            config_error(format!(
                "could not save configuration: {}",
                error.safe_summary()
            ))
        },
    )?;
    println!("group {name} {}", if enable { "on" } else { "off" });
    Ok(())
}
