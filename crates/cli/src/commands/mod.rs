//! One function per `wayexpand` subcommand; `run` dispatches to them.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub(crate) mod backend;
pub(crate) mod check;
pub(crate) mod compatibility;
pub(crate) mod config;
pub(crate) mod config_inspect;
pub(crate) mod context;
pub(crate) mod daemon;
pub(crate) mod debug;
pub(crate) mod espanso_hub;
pub(crate) mod health;
pub(crate) mod ibus;
pub(crate) mod import_add;
pub(crate) mod install;
pub(crate) mod json_schema;
pub(crate) mod library;
pub(crate) mod metrics;
pub(crate) mod new;
pub(crate) mod pack_lock;
pub(crate) mod pack_quality;
pub(crate) mod pack_trust;
pub(crate) mod profile;
pub(crate) mod recovery;
pub(crate) mod reset;
pub(crate) mod restore;
pub(crate) mod service;
pub(crate) mod shortcut;
pub(crate) mod system;
pub(crate) mod upgrade;
pub(crate) mod why;
pub(crate) mod workflow;

/// The remaining command-line arguments after the subcommand name.
pub(crate) type Args = std::iter::Skip<std::env::Args>;

/// Pick the CLI/GUI pair that owns the active user installation when a
/// developer build is reporting on that installation. Otherwise keep the
/// current-executable resolver so commands remain runnable outside PATH.
fn preferred_report_command(binary: &str) -> String {
    let identity = crate::doctor::status::cli_install_identity();
    let fallback = install::make_cli_command_runnable(binary.to_owned());
    let active_command = (identity.cli_matches_active_user_install == Some(false))
        .then_some(identity.active_user_cli.as_deref())
        .flatten()
        .filter(|path| executable_file(path))
        .and_then(|active_cli| active_install_command_path(active_cli, binary))
        .filter(|path| executable_file(path));
    select_report_command(
        active_command.as_deref(),
        identity.cli_matches_active_user_install,
        fallback,
    )
}

fn executable_file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

fn active_install_command_path(active_cli: &Path, binary: &str) -> Option<PathBuf> {
    if binary == "wayexpand" {
        Some(active_cli.to_path_buf())
    } else {
        active_cli.parent().map(|directory| directory.join(binary))
    }
}

fn select_report_command(
    active_command: Option<&Path>,
    cli_matches_active_install: Option<bool>,
    fallback: String,
) -> String {
    if cli_matches_active_install != Some(false) {
        return fallback;
    }
    let Some(active_command) = active_command else {
        return fallback;
    };
    shell_single_quote(&active_command.to_string_lossy())
}

/// Rewrite suggested commands so they still work when WayExpand was launched
/// by an absolute path from an installation directory that is not on PATH.
pub(crate) fn runnable_cli_suggestion(suggestion: &str) -> String {
    let cli = preferred_report_command("wayexpand");
    let gui = preferred_report_command("wayexpand-gui");
    substitute_cli_names(suggestion, &cli, &gui)
}

/// Rewrite action text across human and automation reports to use the same
/// CLI and GUI installation that produced the report.
pub(crate) fn make_report_actions_runnable(report: &mut serde_json::Value) {
    let cli = preferred_report_command("wayexpand");
    let gui = preferred_report_command("wayexpand-gui");
    rewrite_report_actions_with(report, &cli, &gui);
}

fn rewrite_report_actions_with(report: &mut serde_json::Value, cli: &str, gui: &str) {
    rewrite_action_fields(report, cli, gui);
}

fn rewrite_action_fields(value: &mut serde_json::Value, cli: &str, gui: &str) {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, field) in fields.iter_mut() {
                if matches!(
                    key.as_str(),
                    "suggested_actions"
                        | "suggested_action"
                        | "next_action"
                        | "fix"
                        | "remediation"
                ) {
                    match field {
                        serde_json::Value::Array(actions) => {
                            for action in actions {
                                rewrite_action(action, cli, gui);
                            }
                        }
                        _ => rewrite_action(field, cli, gui),
                    }
                } else {
                    rewrite_action_fields(field, cli, gui);
                }
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                rewrite_action_fields(value, cli, gui);
            }
        }
        _ => {}
    }
}

fn rewrite_action(action: &mut serde_json::Value, cli: &str, gui: &str) {
    let Some(text) = action.as_str().map(str::to_owned) else {
        return;
    };
    *action = serde_json::Value::String(substitute_cli_names(&text, cli, gui));
}

fn substitute_cli_names(suggestion: &str, cli: &str, gui: &str) -> String {
    let suggestion = suggestion
        .replace("`wayexpand-gui ", &format!("`{gui} "))
        .replace("`wayexpand-gui`", &format!("`{gui}`"))
        .replace("`wayexpand ", &format!("`{cli} "))
        .replace("`wayexpand`", &format!("`{cli}`"));
    replace_plain_command(&suggestion, cli, gui)
}

fn replace_plain_command(suggestion: &str, cli: &str, gui: &str) -> String {
    let mut result = suggestion.to_owned();
    for (name, executable) in [("wayexpand-gui", gui), ("wayexpand", cli)] {
        if result == name {
            result = executable.to_owned();
        } else if let Some(arguments) = result.strip_prefix(&format!("{name} ")) {
            result = format!("{executable} {arguments}");
        }
    }
    for (prefix, name, executable) in [
        ("run ", "wayexpand-gui", gui),
        ("Run ", "wayexpand-gui", gui),
        ("then run ", "wayexpand-gui", gui),
        ("Then run ", "wayexpand-gui", gui),
        ("and run ", "wayexpand-gui", gui),
        ("And run ", "wayexpand-gui", gui),
        ("rerun ", "wayexpand-gui", gui),
        ("Rerun ", "wayexpand-gui", gui),
        ("open ", "wayexpand-gui", gui),
        ("Open ", "wayexpand-gui", gui),
        ("use ", "wayexpand-gui", gui),
        ("Use ", "wayexpand-gui", gui),
        ("run ", "wayexpand", cli),
        ("Run ", "wayexpand", cli),
        ("then run ", "wayexpand", cli),
        ("Then run ", "wayexpand", cli),
        ("and run ", "wayexpand", cli),
        ("And run ", "wayexpand", cli),
        ("rerun ", "wayexpand", cli),
        ("Rerun ", "wayexpand", cli),
        ("use ", "wayexpand", cli),
        ("Use ", "wayexpand", cli),
    ] {
        for separator in [" ", ".", ",", ";", ":"] {
            result = result.replace(
                &format!("{prefix}{name}{separator}"),
                &format!("{prefix}{executable}{separator}"),
            );
        }
    }
    result
}

/// Render one argument as a safely copyable POSIX-shell word for diagnostics
/// and suggested commands. This string is for display only; execution paths
/// should continue to pass arguments as an argv array.
pub(crate) fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod suggestion_tests {
    use std::path::Path;

    #[test]
    fn active_install_commands_resolve_beside_the_known_cli() {
        let active_cli = Path::new("/home/test user/.local/lib/wayexpand/current/bin/wayexpand");
        assert_eq!(
            super::select_report_command(Some(active_cli), Some(false), "wayexpand-dev".into()),
            "'/home/test user/.local/lib/wayexpand/current/bin/wayexpand'"
        );
        assert_eq!(
            super::select_report_command(
                Some(Path::new(
                    "/home/test user/.local/lib/wayexpand/current/bin/wayexpand-gui",
                )),
                Some(false),
                "wayexpand-gui-dev".into()
            ),
            "'/home/test user/.local/lib/wayexpand/current/bin/wayexpand-gui'"
        );
        assert_eq!(
            super::select_report_command(Some(active_cli), Some(true), "wayexpand-dev".into()),
            "wayexpand-dev"
        );
        assert_eq!(
            super::select_report_command(None, Some(false), "fallback".into()),
            "fallback"
        );
    }

    #[test]
    fn suggested_cli_and_gui_commands_preserve_absolute_paths_with_spaces() {
        let actual = super::substitute_cli_names(
            "Run `wayexpand setup --check`, then open `wayexpand-gui --picker`.",
            "'/opt/Way Expand/bin/wayexpand'",
            "'/opt/Way Expand/bin/wayexpand-gui'",
        );
        assert_eq!(
            actual,
            "Run `'/opt/Way Expand/bin/wayexpand' setup --check`, then open `'/opt/Way Expand/bin/wayexpand-gui' --picker`."
        );

        assert_eq!(
            super::substitute_cli_names(
                "wayexpand repair --check; run wayexpand install-check --json.",
                "'/opt/Way Expand/bin/wayexpand'",
                "'/opt/Way Expand/bin/wayexpand-gui'",
            ),
            "'/opt/Way Expand/bin/wayexpand' repair --check; run '/opt/Way Expand/bin/wayexpand' install-check --json."
        );
        assert_eq!(
            super::substitute_cli_names(
                "The wayexpand command is missing.",
                "'/opt/Way Expand/bin/wayexpand'",
                "'/opt/Way Expand/bin/wayexpand-gui'",
            ),
            "The wayexpand command is missing."
        );

        assert_eq!(
            super::substitute_cli_names(
                "Repair the route, then run wayexpand setup --apply. Rerun wayexpand doctor.",
                "'/opt/Way Expand/bin/wayexpand'",
                "'/opt/Way Expand/bin/wayexpand-gui'",
            ),
            "Repair the route, then run '/opt/Way Expand/bin/wayexpand' setup --apply. Rerun '/opt/Way Expand/bin/wayexpand' doctor."
        );
    }

    #[test]
    fn report_action_rewriting_covers_debug_findings_and_why_sections() {
        let mut report = serde_json::json!({
            "findings": [{"suggested_actions": [
                "wayexpand repair --check",
                "Run `wayexpand doctor`."
            ]}],
            "diagnosis": {"next_action": "Open wayexpand-gui."},
            "desktop_input_route": {"next_action": "Run wayexpand setup."},
            "errors": [{"suggested_action": "Run `wayexpand upgrade --check`."}],
            "ibus": {"checks": [{
                "fix": "Run `wayexpand ibus status --json`.",
                "remediation": "Use wayexpand setup --backend ibus."
            }]}
        });
        super::rewrite_report_actions_with(
            &mut report,
            "'/opt/Way Expand/bin/wayexpand'",
            "'/opt/Way Expand/bin/wayexpand-gui'",
        );
        assert_eq!(
            report["findings"][0]["suggested_actions"][0],
            "'/opt/Way Expand/bin/wayexpand' repair --check"
        );
        assert_eq!(
            report["findings"][0]["suggested_actions"][1],
            "Run `'/opt/Way Expand/bin/wayexpand' doctor`."
        );
        assert_eq!(
            report["diagnosis"]["next_action"],
            "Open '/opt/Way Expand/bin/wayexpand-gui'."
        );
        assert_eq!(
            report["desktop_input_route"]["next_action"],
            "Run '/opt/Way Expand/bin/wayexpand' setup."
        );
        assert_eq!(
            report["errors"][0]["suggested_action"],
            "Run `'/opt/Way Expand/bin/wayexpand' upgrade --check`."
        );
        assert_eq!(
            report["ibus"]["checks"][0]["fix"],
            "Run `'/opt/Way Expand/bin/wayexpand' ibus status --json`."
        );
        assert_eq!(
            report["ibus"]["checks"][0]["remediation"],
            "Use '/opt/Way Expand/bin/wayexpand' setup --backend ibus."
        );
    }
}
