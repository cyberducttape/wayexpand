//! JSON Schema (draft 2020-12) for the TOML configuration, for editors such
//! as Taplo / Even Better TOML. `Config` stays authoritative: the tests
//! below compare every object's properties and every enum's values with the
//! lists serde itself reports, so the schema cannot drift from the code.

use serde_json::{json, Map, Value};
use wayexpand_core::limits;

/// `$id` of the published schema. Editors resolve it through the
/// `#:schema` directive or a path to the installed copy.
pub(crate) const SCHEMA_ID: &str =
    "https://raw.githubusercontent.com/cyberducttape/wayexpand/main/schemas/wayexpand-config.schema.json";

fn string(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn boolean(description: &str, default: bool) -> Value {
    json!({ "type": "boolean", "default": default, "description": description })
}

fn integer(description: &str, minimum: u64, maximum: Option<u64>, default: Option<u64>) -> Value {
    let mut value = json!({ "type": "integer", "minimum": minimum, "description": description });
    if let Some(maximum) = maximum {
        value["maximum"] = json!(maximum);
    }
    if let Some(default) = default {
        value["default"] = json!(default);
    }
    value
}

fn strings(description: &str, max_items: Option<usize>) -> Value {
    let mut value = json!({
        "type": "array",
        "items": { "type": "string" },
        "description": description,
    });
    if let Some(max_items) = max_items {
        value["maxItems"] = json!(max_items);
    }
    value
}

fn one_of(description: &str, values: &[&str], default: &str) -> Value {
    json!({ "enum": values, "default": default, "description": description })
}

fn object(description: &str, properties: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let properties: Map<String, Value> = properties
        .into_iter()
        .map(|(name, schema)| (name.to_owned(), schema))
        .collect();
    let mut value = json!({
        "type": "object",
        "description": description,
        "additionalProperties": false,
        "properties": properties,
    });
    if !required.is_empty() {
        value["required"] = json!(required);
    }
    value
}

pub(crate) const MATCH_MODES: &[&str] = &["immediate", "word-boundary", "regex"];
pub(crate) const DELIVERIES: &[&str] = &["insert", "generate_only"];
pub(crate) const FONT_SCALES: &[&str] = &["small", "normal", "large", "extra-large", "huge"];
pub(crate) const CLIPBOARD_MODES: &[&str] = &["prefetch", "fresh", "disabled"];
pub(crate) const COMPATIBILITY_MODES: &[&str] = &["off", "tracked-focus", "untracked-focus"];
pub(crate) const TERMINAL_PASTE: &[&str] = &["off", "multiline", "always"];
pub(crate) const PASTE_SELECTIONS: &[&str] = &["clipboard", "primary"];
pub(crate) const COMMAND_ENVIRONMENTS: &[&str] = &["minimal", "inherit"];
pub(crate) const REPLACEMENT_GUARANTEES: &[&str] =
    &["unsupported", "best-effort", "verified", "atomic"];

fn command() -> Value {
    let command = wayexpand_core::COMMAND_LIMITS;
    object(
        "A program to run, or a named broker action. Its standard output is the replacement.",
        vec![
            (
                "action",
                string("Named action of the action broker, instead of `program`."),
            ),
            (
                "program",
                string("Program to run; an absolute path when organization policy requires one."),
            ),
            (
                "args",
                strings("Arguments, passed without a shell.", Some(command.max_args)),
            ),
            (
                "timeout_ms",
                integer(
                    "Time limit in milliseconds.",
                    1,
                    Some(command.max_timeout_ms),
                    Some(500),
                ),
            ),
            (
                "cache_ms",
                integer(
                    "Reuse the output for this long; 0 runs the command every time.",
                    0,
                    Some(command.max_cache_ms),
                    Some(0),
                ),
            ),
            (
                "environment",
                one_of(
                    "`minimal` passes only PATH and the names in `pass_env`.",
                    COMMAND_ENVIRONMENTS,
                    "minimal",
                ),
            ),
            (
                "pass_env",
                strings(
                    "Environment variables passed to the program.",
                    Some(command.max_env_vars),
                ),
            ),
        ],
        &[],
    )
}

fn expansion() -> Value {
    object(
        "One snippet: typing `trigger` replaces it with `replacement`.",
        vec![
            (
                "id",
                json!({
                    "type": "string",
                    "format": "uuid",
                    "description": "Stable identity, independent of the trigger. Assigned automatically when missing.",
                }),
            ),
            (
                "trigger",
                json!({
                    "type": "string",
                    "minLength": 1,
                    "description": format!(
                        "Text that starts the expansion (at most {} characters).",
                        limits::MAX_TRIGGER_CHARS
                    ),
                }),
            ),
            (
                "aliases",
                strings("More triggers for the same replacement.", Some(limits::MAX_ALIASES)),
            ),
            (
                "replacement",
                string("Text to insert. A template: see docs/TEMPLATES.md for `{{...}}` variables."),
            ),
            (
                "html",
                string("Formatted version of `replacement`, as HTML, pasted into apps that are not terminals where WayExpand can paste. Both must be static text."),
            ),
            (
                "delivery",
                one_of(
                    "`generate_only` keeps the snippet out of typing; render it with `wayexpand new`.",
                    DELIVERIES,
                    "insert",
                ),
            ),
            (
                "description",
                json!({ "type": "string", "maxLength": limits::MAX_DESCRIPTION_CHARS, "description": "Shown in the picker and library." }),
            ),
            (
                "tags",
                strings("Labels for searching and filtering.", Some(limits::MAX_TAGS)),
            ),
            (
                "category",
                json!({ "type": "string", "maxLength": limits::MAX_CATEGORY_CHARS, "description": "Group shown in the library." }),
            ),
            (
                "group",
                json!({ "type": "string", "maxLength": limits::MAX_GROUP_CHARS, "description": "Snippet group; list it in `disabled_groups` to switch the whole group off." }),
            ),
            (
                "app_filter",
                strings(
                    "Apps where the snippet may expand: exact app IDs, or `app_id_exact:`, `app_id_glob:`, `title_contains:`. Empty means everywhere; with no known window a filtered snippet never expands.",
                    Some(limits::MAX_APP_FILTERS),
                ),
            ),
            (
                "match_mode",
                one_of(
                    "`immediate` expands on the last trigger character; `word-boundary` waits for a boundary and refuses inside words; `regex` treats the trigger as a pattern whose named groups the replacement reads with `{{capture:NAME}}`.",
                    MATCH_MODES,
                    "immediate",
                ),
            ),
            ("command", command()),
            ("enabled", boolean("Disabled snippets never expand.", true)),
            (
                "propagate_case",
                boolean("Typing the trigger capitalized or in capitals does the same to the replacement.", false),
            ),
            (
                "output_file",
                string("File name `wayexpand new` writes this snippet to, relative to the current directory."),
            ),
        ],
        &["trigger", "replacement"],
    )
}

fn hotkey() -> Value {
    object(
        "A key chord that runs a command.",
        vec![
            ("chord", string("Key chord, for example `Ctrl+Alt+D`.")),
            (
                "description",
                json!({ "type": "string", "maxLength": limits::MAX_HOTKEY_DESCRIPTION_CHARS }),
            ),
            ("command", command()),
            ("enabled", boolean("Disabled hotkeys do nothing.", true)),
        ],
        &["chord", "command"],
    )
}

fn settings() -> Value {
    object(
        "Behavior of this library. See docs/OPERATIONS.md.",
        vec![
            (
                "max_buffer_chars",
                integer("Characters of typing history kept for matching.", 1, Some(4096), Some(128)),
            ),
            (
                "undo_chord",
                string("Chord that reverts the last expansion right after it, for example `Ctrl+Z`; `off` disables it."),
            ),
            (
                "disabled_groups",
                strings("Snippet groups that are switched off.", Some(limits::MAX_DISABLED_GROUPS)),
            ),
            ("font_scale", one_of("Text size in the GUI.", FONT_SCALES, "normal")),
            (
                "libei_token_persistence",
                boolean("Remember the remote-desktop portal's consent between sessions.", true),
            ),
            (
                "fcitx5_direct_commit",
                boolean("Use an installed Fcitx5 direct-commit bridge on the libei route.", false),
            ),
            (
                "template_env",
                strings("Environment variables templates may read with `{{env:NAME}}`.", Some(limits::MAX_TEMPLATE_ENV)),
            ),
            (
                "allow_clipboard",
                boolean("Allow the `{{clipboard}}` variable. Off by default: clipboards hold secrets.", false),
            ),
            (
                "clipboard_mode",
                one_of("When `{{clipboard}}` is read.", CLIPBOARD_MODES, "prefetch"),
            ),
            (
                "usage_stats",
                boolean("Count expansions locally (IDs and dates, never text).", true),
            ),
            (
                "compatibility_mode",
                one_of(
                    "Let non-atomic routes replace triggers. Set by `wayexpand setup`.",
                    COMPATIBILITY_MODES,
                    "off",
                ),
            ),
            (
                "keystroke_max_chars",
                integer(
                    "Longest text a paced keystroke route types.",
                    1,
                    Some(wayexpand_core::MAX_KEYSTROKE_MAX_CHARS as u64),
                    Some(wayexpand_core::DEFAULT_KEYSTROKE_MAX_CHARS as u64),
                ),
            ),
            (
                "ibus_commit_max_chars",
                integer(
                    "Longest replacement the IBus route commits.",
                    1,
                    Some(wayexpand_core::MAX_IBUS_COMMIT_MAX_CHARS as u64),
                    Some(wayexpand_core::DEFAULT_IBUS_COMMIT_MAX_CHARS as u64),
                ),
            ),
            (
                "terminal_apps",
                strings("Terminal apps, by app ID or verified executable.", None),
            ),
            (
                "raw_capture_apps",
                strings("More apps owned by the evdev fallback beside IBus.", None),
            ),
            (
                "raw_capture_fallback_enabled",
                boolean("Hand `terminal_apps` and `raw_capture_apps` to the evdev companion. Set by setup.", false),
            ),
            (
                "terminal_paste",
                one_of("Paste replacements into terminals instead of typing them.", TERMINAL_PASTE, "off"),
            ),
            (
                "terminal_paste_allow_clipboard_loss",
                boolean("Allow terminal paste to replace clipboard contents it cannot restore.", false),
            ),
            (
                "terminal_paste_allow_multiline_typing",
                boolean("Allow typing multi-line replacements into terminals when paste is unavailable.", false),
            ),
            (
                "terminal_paste_selection",
                one_of("Selection terminal paste uses: the clipboard with Ctrl+Shift+V, or the primary selection with Shift+Insert.", PASTE_SELECTIONS, "clipboard"),
            ),
            (
                "refusal_notifications",
                boolean("Notify when a snippet cannot be typed here.", true),
            ),
            (
                "ibus_terminal_preedit",
                boolean("Experimental: let the IBus engine expand in terminals by holding a possible trigger as preedit. Held characters show even at password prompts.", false),
            ),
            (
                "ibus_preedit_without_surrounding",
                boolean("Let the IBus engine hold a possible trigger as preedit in ordinary, non-sensitive fields whose surrounding text is missing or unreliable, such as some browser fields. No client text is deleted.", false),
            ),
        ],
        &[],
    )
}

fn organization() -> Value {
    let flag = |description| boolean(description, false);
    object(
        "Organization policy. Normally set by an administrator's policy file, not here.",
        vec![
            ("safe_mode", flag("Enforce the policy strictly.")),
            ("disable_commands", flag("Refuse command-backed snippets.")),
            (
                "require_broker_actions",
                flag("Allow commands only as named broker actions."),
            ),
            ("disable_hotkeys", flag("Refuse hotkeys.")),
            (
                "require_absolute_commands",
                flag("Require absolute command paths."),
            ),
            (
                "disable_title_matching",
                flag("Ignore `title_contains:` app filters."),
            ),
            (
                "allow_weak_app_filters",
                flag("Allow weak app filters in safe mode."),
            ),
            (
                "require_atomic_replace",
                flag("Allow only atomic replacement routes."),
            ),
            (
                "require_exclusive_capture",
                flag("Require one capture route."),
            ),
            (
                "minimum_replacement_guarantee",
                json!({ "enum": REPLACEMENT_GUARANTEES, "description": "Weakest replacement guarantee an output route may have." }),
            ),
            (
                "require_sensitive_focus",
                flag("Require routes that detect password fields."),
            ),
            (
                "require_composition_aware",
                flag("Require routes that see input-method composition."),
            ),
            (
                "require_verified_insert_target",
                flag("Require a verified insertion target."),
            ),
            (
                "disable_control_socket_mutations",
                flag("Make the control socket read-only."),
            ),
            (
                "max_replacement_size",
                integer(
                    "Largest replacement in bytes; 0 is unlimited, otherwise at least 256.",
                    0,
                    None,
                    Some(0),
                ),
            ),
            (
                "allowed_backends",
                strings("Backends that may run; empty allows all.", None),
            ),
            (
                "allowed_packs",
                strings("Packs that may load; empty allows all.", None),
            ),
            ("require_signed_packs", flag("Load only signed packs.")),
            ("pack_signers_file", string("File of trusted pack signers.")),
            ("disable_clipboard", flag("Refuse `{{clipboard}}`.")),
            ("disable_template_env", flag("Refuse `{{env:NAME}}`.")),
            (
                "allow_secret_clipboard_delivery",
                flag("Allow clipboard delivery of secret-classified text."),
            ),
            ("audit_prefix", string("Prefix for audit log lines.")),
        ],
        &[],
    )
}

/// The complete schema document.
pub(crate) fn config_schema() -> Value {
    let mut schema = object(
        "WayExpand snippet library (expansions.toml).",
        vec![
            (
                "expansion",
                json!({ "type": "array", "items": { "$ref": "#/$defs/ExpansionConfig" } }),
            ),
            (
                "hotkey",
                json!({ "type": "array", "items": { "$ref": "#/$defs/HotkeyConfig" } }),
            ),
            ("settings", json!({ "$ref": "#/$defs/Settings" })),
            (
                "organization",
                json!({ "$ref": "#/$defs/OrganizationPolicy" }),
            ),
        ],
        &[],
    );
    schema["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    schema["$id"] = json!(SCHEMA_ID);
    schema["title"] = json!("WayExpand configuration");
    schema["$defs"] = json!({
        "ExpansionConfig": expansion(),
        "HotkeyConfig": hotkey(),
        "CommandConfig": command(),
        "Settings": settings(),
        "OrganizationPolicy": organization(),
    });
    schema
}

/// The coding-agent skill, as shipped in `skills/wayexpand/SKILL.md`.
pub(crate) const AGENT_SKILL: &str = include_str!("../../../../skills/wayexpand/SKILL.md");

/// `wayexpand agent-skill [--install DIR [--force]]`: print the skill, or
/// write it to `DIR/wayexpand/SKILL.md` for an agent that loads skills
/// from `DIR`. Nothing is written without an explicit directory.
pub(crate) fn agent_skill_command(args: super::Args) -> anyhow::Result<()> {
    const USAGE: &str = "usage: wayexpand agent-skill [--install DIR [--force]]";
    let mut install = None;
    let mut force = false;
    let mut args = args.peekable();
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--install" => {
                install = Some(
                    args.next()
                        .ok_or_else(|| crate::errors::usage_error(USAGE))?,
                )
            }
            "--force" => force = true,
            _ => return Err(crate::errors::usage_error(USAGE)),
        }
    }
    let Some(directory) = install else {
        if force {
            return Err(crate::errors::usage_error(USAGE));
        }
        print!("{AGENT_SKILL}");
        return Ok(());
    };
    let skill_directory = std::path::Path::new(&directory).join("wayexpand");
    let path = skill_directory.join("SKILL.md");
    std::fs::create_dir_all(&skill_directory).map_err(|error| {
        anyhow::anyhow!("could not create {}: {error}", skill_directory.display())
    })?;
    // Refuse to replace a skill the user may have edited, and never follow
    // a symlink planted at the destination.
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if force {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() => {
                anyhow::bail!("{} exists and is not a regular file", path.display())
            }
            _ => {}
        }
        options.create(true).truncate(true);
    } else {
        options.create_new(true);
    }
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = options
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o644)
        .open(&path)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => anyhow::anyhow!(
                "{} already exists; pass --force to replace it",
                path.display()
            ),
            _ => anyhow::anyhow!("could not write {}: {error}", path.display()),
        })?;
    file.write_all(AGENT_SKILL.as_bytes())?;
    println!("Installed {}", path.display());
    Ok(())
}

/// Property names of one definition, in schema order.
pub(crate) fn field_names(schema: &Value, definition: &str) -> Vec<String> {
    schema["$defs"][definition]["properties"]
        .as_object()
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// The names serde lists in "expected one of `a`, `b`" for `toml`.
    fn serde_expected(toml: &str) -> BTreeSet<String> {
        let error = wayexpand_core::Config::parse(toml)
            .expect_err("the probe is invalid")
            .to_string();
        let list = error
            .split("expected one of ")
            .nth(1)
            .or_else(|| error.split("expected ").nth(1))
            .unwrap_or_else(|| panic!("no expected list in {error}"));
        // Serde writes "one of `a`, `b`, `c`", "`a` or `b`", or "`a`".
        list.replace(" or ", ", ")
            .split(", ")
            .map(|item| item.trim().split('`').nth(1).unwrap_or_default().to_owned())
            .filter(|item| !item.is_empty())
            .collect()
    }

    fn properties(schema: &Value, pointer: &str) -> BTreeSet<String> {
        schema
            .pointer(pointer)
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{pointer} is an object"))
            .keys()
            .cloned()
            .collect()
    }

    fn values(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|value| (*value).to_owned()).collect()
    }

    const EXPANSION: &str = "[[expansion]]\ntrigger = 'a'\nreplacement = 'b'\n";

    #[test]
    fn every_object_lists_exactly_the_fields_serde_accepts() {
        let schema = config_schema();
        for (pointer, probe) in [
            ("/properties", "unknown_probe = 1\n".to_owned()),
            (
                "/$defs/ExpansionConfig/properties",
                format!("{EXPANSION}unknown_probe = 1\n"),
            ),
            (
                "/$defs/HotkeyConfig/properties",
                "[[hotkey]]\nchord = 'Ctrl+Alt+D'\nunknown_probe = 1\n[hotkey.command]\nprogram = '/bin/true'\n"
                    .to_owned(),
            ),
            (
                "/$defs/CommandConfig/properties",
                format!("{EXPANSION}[expansion.command]\nunknown_probe = 1\n"),
            ),
            ("/$defs/Settings/properties", "[settings]\nunknown_probe = 1\n".to_owned()),
            (
                "/$defs/OrganizationPolicy/properties",
                "[organization]\nunknown_probe = 1\n".to_owned(),
            ),
        ] {
            assert_eq!(properties(&schema, pointer), serde_expected(&probe), "{pointer}");
        }
    }

    #[test]
    fn every_enum_lists_exactly_the_values_serde_accepts() {
        for (list, probe) in [
            (MATCH_MODES, format!("{EXPANSION}match_mode = 'unknown-probe'\n")),
            (DELIVERIES, format!("{EXPANSION}delivery = 'unknown-probe'\n")),
            (
                COMMAND_ENVIRONMENTS,
                format!("{EXPANSION}[expansion.command]\nprogram = '/bin/true'\nenvironment = 'unknown-probe'\n"),
            ),
            (FONT_SCALES, "[settings]\nfont_scale = 'unknown-probe'\n".to_owned()),
            (CLIPBOARD_MODES, "[settings]\nclipboard_mode = 'unknown-probe'\n".to_owned()),
            (
                COMPATIBILITY_MODES,
                "[settings]\ncompatibility_mode = 'unknown-probe'\n".to_owned(),
            ),
            (TERMINAL_PASTE, "[settings]\nterminal_paste = 'unknown-probe'\n".to_owned()),
            (
                PASTE_SELECTIONS,
                "[settings]\nterminal_paste_selection = 'unknown-probe'\n".to_owned(),
            ),
            (
                REPLACEMENT_GUARANTEES,
                "[organization]\nminimum_replacement_guarantee = 'unknown-probe'\n".to_owned(),
            ),
        ] {
            assert_eq!(values(list), serde_expected(&probe), "{probe}");
        }
    }

    #[test]
    fn the_published_file_is_the_generated_schema() {
        let published = include_str!("../../../../schemas/wayexpand-config.schema.json");
        let generated = format!(
            "{}\n",
            serde_json::to_string_pretty(&config_schema()).unwrap()
        );
        assert!(
            published == generated,
            "schemas/wayexpand-config.schema.json is stale; regenerate it with \
             `wayexpand schema --json-schema > schemas/wayexpand-config.schema.json`"
        );
    }

    #[test]
    fn a_full_example_has_no_unknown_keys() {
        // Every documented default round-trips through the real parser.
        let schema = config_schema();
        let mut settings = String::from("[settings]\n");
        for (name, property) in schema["$defs"]["Settings"]["properties"]
            .as_object()
            .unwrap()
        {
            if let Some(default) = property.get("default") {
                let value = match default {
                    Value::String(text) => format!("'{text}'"),
                    other => other.to_string(),
                };
                settings.push_str(&format!("{name} = {value}\n"));
            }
        }
        wayexpand_core::Config::parse(&settings).unwrap();
    }
}
