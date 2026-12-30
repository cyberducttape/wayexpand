//! What setup does around starting a capture service: give the systemd user
//! manager this session's desktop environment, and confirm that the daemon
//! actually came up on the requested route.
//!
//! The daemon runs under the systemd user manager, whose environment is not
//! the session's: a manager started before the compositor, or left over from
//! an earlier session, can lack the active display variables or carry another
//! compositor's IPC socket. Setup probes capabilities from its own
//! environment, so without this the recommended route could be one the
//! service cannot reach. And `systemctl start` returns once a `Type=simple`
//! unit is spawned, which proves nothing about the connection the daemon
//! makes afterwards.

use std::{
    collections::BTreeMap,
    env,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::route_topology::{Selection, Topology};
use anyhow::{bail, Context, Result};
use wayexpand_core::{DaemonStatus, CONTROL_STATUS_SCHEMA};

/// Session variables the service reads to reach and identify the desktop.
/// They are imported when this session has them and the manager does not
/// (or has another value).
const SESSION_VARIABLES: [&str; 18] = [
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "SWAYSOCK",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "NIRI_SOCKET",
    "LABWC_PID",
    "MIRACLESOCK",
    "WAYEXPAND_SEAT",
    // The GUI can be opened on a non-default library; the daemon must load
    // that same source for its setup readiness check to be meaningful.
    "WAYEXPAND_CONFIG",
    // Explicit direct EIS configuration takes precedence over portal
    // discovery and must reach the same backend process setup probed.
    "LIBEI_SOCKET",
    // Explicit single-layout fallback for evdev desktops without a live
    // compositor layout provider. These are synchronized as a complete set.
    "WAYEXPAND_XKB_FALLBACK_LAYOUT",
    "WAYEXPAND_XKB_FALLBACK_VARIANT",
    "WAYEXPAND_XKB_FALLBACK_MODEL",
    "WAYEXPAND_XKB_FALLBACK_OPTIONS",
    // Experimental protocol opt-in for River and otherwise unclassified
    // compositors; it is never inferred from protocol presence alone.
    "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH",
];

/// Compositor IPC variables that select a window tracker. One left in the
/// manager from another session would make the service treat this desktop
/// as that compositor, so it is removed when this session does not set it.
const SESSION_SPECIFIC_VARIABLES: [&str; 10] = [
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "SWAYSOCK",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "NIRI_SOCKET",
    "LABWC_PID",
    "MIRACLESOCK",
];

// These settings are an all-or-nothing WayExpand configuration. If a later
// setup session omits one, remove the manager's old value so layout variants,
// models, options, and experimental consent cannot leak across sessions.
const REPLACE_ON_ABSENCE_VARIABLES: [&str; 5] = [
    "WAYEXPAND_XKB_FALLBACK_LAYOUT",
    "WAYEXPAND_XKB_FALLBACK_VARIANT",
    "WAYEXPAND_XKB_FALLBACK_MODEL",
    "WAYEXPAND_XKB_FALLBACK_OPTIONS",
    "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH",
];

const PERSISTENT_SESSION_SETTING_VARIABLES: [&str; 5] = REPLACE_ON_ABSENCE_VARIABLES;
const XKB_FALLBACK_VARIABLES: [&str; 4] = [
    "WAYEXPAND_XKB_FALLBACK_LAYOUT",
    "WAYEXPAND_XKB_FALLBACK_VARIANT",
    "WAYEXPAND_XKB_FALLBACK_MODEL",
    "WAYEXPAND_XKB_FALLBACK_OPTIONS",
];
const SESSION_SETTINGS_FILE: &str = "session-settings.json";

fn session_settings_path() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|path| !path.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })?;
    base.is_absolute()
        .then(|| base.join("wayexpand").join(SESSION_SETTINGS_FILE))
}

/// Preferences here describe optional compatibility routes. A damaged file or
/// unusable static map must not prevent setup from choosing a native route.
/// Keep strict reads for edits; only planning degrades this optional state.
fn read_session_settings_for_planning() -> BTreeMap<String, String> {
    let Some(path) = session_settings_path() else {
        return BTreeMap::new();
    };
    read_session_settings_for_planning_at(&path)
}

fn read_session_settings_for_planning_at(path: &Path) -> BTreeMap<String, String> {
    let mut values = match read_persistent_session_settings_at(path) {
        Ok(values) => values,
        Err(error) => {
            eprintln!("WayExpand ignored unreadable saved session preferences ({error:#}). To move the file aside without parsing it, run `wayexpand setup --quarantine-session-settings`.");
            return BTreeMap::new();
        }
    };

    let layout = XKB_FALLBACK_VARIABLES
        .iter()
        .filter_map(|name| {
            values
                .get(*name)
                .map(|value| ((*name).to_owned(), value.clone()))
        })
        .collect::<BTreeMap<_, _>>();
    if !layout.is_empty() && validate_persistent_session_settings(&layout).is_err() {
        for name in XKB_FALLBACK_VARIABLES {
            values.remove(name);
        }
        eprintln!("WayExpand ignored the invalid saved fixed keyboard layout and continued setup without that optional fallback. Run `wayexpand setup --quarantine-session-settings` to move all saved session preferences aside without parsing them, or `wayexpand setup --clear-static-layout` if the settings file is readable.");
    }
    if values
        .get("WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH")
        .is_some_and(|value| value != "1")
    {
        values.remove("WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH");
        eprintln!("WayExpand ignored an invalid saved experimental pass-through setting. Run `wayexpand setup --quarantine-session-settings` to move saved preferences aside without parsing them.");
    }
    values
}

/// Return a content-free explanation when saved optional session preferences
/// need repair. Planning deliberately ignores these errors so a broken XKB
/// fallback cannot block an unrelated native route; diagnostics use this to
/// expose the recovery action instead of leaving the preference silently
/// stale.
#[cfg(test)]
fn persistent_session_settings_problem_at(path: &Path) -> Option<&'static str> {
    let values = match read_persistent_session_settings_at(path) {
        Ok(values) => values,
        Err(_) => return Some("saved session preferences cannot be read"),
    };
    if validate_persistent_session_settings(&values).is_err() {
        return Some("saved fixed keyboard layout is invalid");
    }
    if values
        .get("WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH")
        .is_some_and(|value| value != "1")
    {
        return Some("saved experimental input-method setting is invalid");
    }
    None
}

fn read_persistent_session_settings_at(path: &std::path::Path) -> Result<BTreeMap<String, String>> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BTreeMap::new());
        }
        Err(error) => return Err(error.into()),
    };
    let values = serde_json::from_str::<BTreeMap<String, String>>(&contents).map_err(|error| {
        anyhow::anyhow!(
            "invalid WayExpand session settings at {}: {error}",
            path.display()
        )
    })?;
    Ok(values
        .into_iter()
        .filter(|(name, value)| {
            PERSISTENT_SESSION_SETTING_VARIABLES.contains(&name.as_str())
                && !value.is_empty()
                && !value.chars().any(char::is_control)
        })
        .collect())
}

fn persist_session_settings_at(
    path: &Path,
    current_session: impl Fn(&str) -> Option<String>,
) -> Result<usize> {
    let mut session = BTreeMap::new();
    for name in PERSISTENT_SESSION_SETTING_VARIABLES {
        if let Some(value) = current_session(name) {
            if value.chars().any(char::is_control) {
                bail!("{name} contains control characters and cannot be persisted");
            }
            session.insert(name.to_owned(), (!value.is_empty()).then_some(value));
        }
    }
    let previous = read_persistent_session_settings_at(path)?;
    let values = merge_session_settings(&previous, |name| session.get(name).cloned());
    validate_persistent_session_settings(&values)?;
    write_persistent_session_settings_at(path, &values)?;
    Ok(values.len())
}

pub(crate) fn clear_persistent_experimental_setting() -> Result<bool> {
    let Some(path) = session_settings_path() else {
        bail!("could not resolve the user's absolute XDG config directory");
    };
    let removed = clear_persistent_experimental_setting_at(&path)?;
    if !crate::setup::run_setup_command(
        "systemctl",
        &[
            "--user",
            "unset-environment",
            "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH",
        ],
    )?
    .success()
    {
        bail!("the saved experimental preference was removed, but systemd did not clear WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH; retry `wayexpand setup --clear-experimental-settings` before restarting WayExpand");
    }
    Ok(removed)
}

pub(crate) fn clear_persistent_static_layout() -> Result<bool> {
    let Some(path) = session_settings_path() else {
        bail!("could not resolve the user's absolute XDG config directory");
    };
    let removed = clear_persistent_static_layout_at(&path)?;
    if !crate::setup::run_setup_command(
        "systemctl",
        &[
            "--user",
            "unset-environment",
            "WAYEXPAND_XKB_FALLBACK_LAYOUT",
            "WAYEXPAND_XKB_FALLBACK_VARIANT",
            "WAYEXPAND_XKB_FALLBACK_MODEL",
            "WAYEXPAND_XKB_FALLBACK_OPTIONS",
        ],
    )?
    .success()
    {
        bail!("the saved static keyboard layout was removed, but systemd could not clear its session values; retry `wayexpand setup --clear-static-layout` before restarting WayExpand");
    }
    Ok(removed)
}

/// Move the complete preference file aside without reading or parsing it.
/// This is the recovery path for malformed JSON and preferences that cannot
/// be decoded by the current version.
pub(crate) fn quarantine_persistent_session_settings() -> Result<Option<PathBuf>> {
    let Some(path) = session_settings_path() else {
        bail!("could not resolve the user's absolute XDG config directory");
    };
    let quarantined = quarantine_session_settings_at(&path)?;
    let mut arguments = vec!["--user", "unset-environment"];
    arguments.extend(PERSISTENT_SESSION_SETTING_VARIABLES);
    if !crate::setup::run_setup_command("systemctl", &arguments)?.success() {
        bail!("saved session preferences were quarantined, but systemd could not clear their session values; retry `wayexpand setup --quarantine-session-settings` before restarting WayExpand");
    }
    Ok(quarantined)
}

fn quarantine_session_settings_at(path: &Path) -> Result<Option<PathBuf>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(metadata) if !metadata.file_type().is_file() => {
            bail!(
                "{} is not a regular session-preferences file; it was left untouched",
                path.display()
            );
        }
        Ok(_) => {}
    }
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid session settings path"))?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let destination = path.with_file_name(format!(
        "{SESSION_SETTINGS_FILE}.quarantined.{}.{}",
        std::process::id(),
        nonce
    ));
    fs::rename(path, &destination)?;
    OpenOptions::new().read(true).open(parent)?.sync_all()?;
    Ok(Some(destination))
}

fn clear_persistent_static_layout_at(path: &Path) -> Result<bool> {
    let mut values = read_persistent_session_settings_at(path)?;
    let mut removed = false;
    for name in XKB_FALLBACK_VARIABLES {
        removed |= values.remove(name).is_some();
    }
    if removed {
        write_persistent_session_settings_at(path, &values)?;
    }
    Ok(removed)
}

fn clear_persistent_experimental_setting_at(path: &Path) -> Result<bool> {
    let mut values = read_persistent_session_settings_at(path)?;
    if values
        .remove("WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH")
        .is_none()
    {
        return Ok(false);
    }
    write_persistent_session_settings_at(path, &values)?;
    Ok(true)
}

fn write_persistent_session_settings_at(
    path: &std::path::Path,
    values: &BTreeMap<String, String>,
) -> Result<()> {
    let contents = serde_json::to_vec_pretty(values)?;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid session settings path"))?;
    fs::create_dir_all(parent)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), nonce));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    if let Err(error) = (|| -> std::io::Result<()> {
        file.write_all(&contents)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        OpenOptions::new()
            .read(true)
            .open(parent)?
            .sync_all()
            .map_err(|error| {
                std::io::Error::new(
                    error.kind(),
                    format!(
                        "preferences were replaced, but directory durability is uncertain: {error}"
                    ),
                )
            })?;
        Ok(())
    })() {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

fn session_value_with_preferences(
    name: &str,
    session: impl Fn(&str) -> Option<String>,
    preferences: &BTreeMap<String, String>,
) -> Option<String> {
    if XKB_FALLBACK_VARIABLES.contains(&name) {
        // XKB names describe one compiled map. If this session supplies any
        // part of that map, its omitted fields must stay omitted instead of
        // being filled from an older saved layout.
        let session_replaces_layout = XKB_FALLBACK_VARIABLES
            .iter()
            .any(|variable| session(variable).is_some_and(|value| !value.is_empty()));
        if session_replaces_layout {
            return session(name).filter(|value| !value.is_empty());
        }
    }
    session(name).or_else(|| {
        PERSISTENT_SESSION_SETTING_VARIABLES
            .contains(&name)
            .then(|| preferences.get(name).cloned())
            .flatten()
    })
}

fn merge_session_settings(
    previous: &BTreeMap<String, String>,
    session: impl Fn(&str) -> Option<Option<String>>,
) -> BTreeMap<String, String> {
    let mut merged = previous.clone();
    // The static XKB map is one configuration value. Once the layout itself
    // is explicitly supplied, omitted variant/model/options must not leak
    // forward from an older saved map.
    let replacing_layout = session("WAYEXPAND_XKB_FALLBACK_LAYOUT").is_some()
        || session("WAYEXPAND_XKB_FALLBACK_VARIANT").is_some()
        || session("WAYEXPAND_XKB_FALLBACK_MODEL").is_some()
        || session("WAYEXPAND_XKB_FALLBACK_OPTIONS").is_some();
    if replacing_layout {
        for name in [
            "WAYEXPAND_XKB_FALLBACK_LAYOUT",
            "WAYEXPAND_XKB_FALLBACK_VARIANT",
            "WAYEXPAND_XKB_FALLBACK_MODEL",
            "WAYEXPAND_XKB_FALLBACK_OPTIONS",
        ] {
            merged.remove(name);
        }
    }
    for name in PERSISTENT_SESSION_SETTING_VARIABLES {
        if let Some(value) = session(name) {
            if let Some(value) = value {
                if !value.chars().any(char::is_control) {
                    merged.insert(name.to_owned(), value);
                }
            } else {
                merged.remove(name);
            }
        }
    }
    merged
}

fn validate_persistent_session_settings(values: &BTreeMap<String, String>) -> Result<()> {
    let has_xkb_detail = [
        "WAYEXPAND_XKB_FALLBACK_VARIANT",
        "WAYEXPAND_XKB_FALLBACK_MODEL",
        "WAYEXPAND_XKB_FALLBACK_OPTIONS",
    ]
    .iter()
    .any(|name| values.contains_key(*name));
    if has_xkb_detail && !values.contains_key("WAYEXPAND_XKB_FALLBACK_LAYOUT") {
        bail!("the saved XKB fallback is incomplete: set WAYEXPAND_XKB_FALLBACK_LAYOUT with its variant/model/options, or clear the fallback layout before saving login settings");
    }
    if let Some(layout) = values.get("WAYEXPAND_XKB_FALLBACK_LAYOUT") {
        let variant = values
            .get("WAYEXPAND_XKB_FALLBACK_VARIANT")
            .map(String::as_str)
            .unwrap_or("");
        let model = values
            .get("WAYEXPAND_XKB_FALLBACK_MODEL")
            .map(String::as_str)
            .unwrap_or("pc105");
        let options = values
            .get("WAYEXPAND_XKB_FALLBACK_OPTIONS")
            .map(String::as_str)
            .unwrap_or("");
        if !valid_xkb_name(layout)
            || !valid_xkb_name(model)
            || !valid_xkb_component(variant, b"_-+")
            || (!options.is_empty()
                && options
                    .split(',')
                    .any(|option| !valid_xkb_component(option, b"_+:-")))
        {
            bail!("the saved XKB fallback contains invalid names");
        }
        let context = xkbcommon_rs::Context::new(0)
            .map_err(|error| anyhow::anyhow!("cannot initialize XKB: {error}"))?;
        let keymap = xkbcommon_rs::Keymap::new_from_names(
            context,
            Some(xkbcommon_rs::xkb_keymap::RuleNames {
                rules: Some("evdev".into()),
                model: Some(model.into()),
                layout: Some(layout.into()),
                variant: Some(variant.into()),
                options: Some(options.into()),
            }),
            0,
        )
        .map_err(|error| anyhow::anyhow!("cannot compile the saved XKB fallback: {error:?}"))?;
        if keymap.num_layouts() != 1 {
            bail!("the saved XKB fallback must resolve to exactly one layout group");
        }
    }
    Ok(())
}

fn valid_xkb_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-+".contains(&byte))
}

fn valid_xkb_component(value: &str, extra: &[u8]) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || extra.contains(&byte))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct EnvironmentChanges {
    pub(crate) import: Vec<&'static str>,
    pub(crate) unset: Vec<&'static str>,
}

impl EnvironmentChanges {
    fn is_empty(&self) -> bool {
        self.import.is_empty() && self.unset.is_empty()
    }
}

/// Read the systemd user manager's environment with every value exact.
/// The manager's D-Bus property carries values verbatim. Where the user bus
/// is unavailable, `systemctl --user show-environment` is decoded instead:
/// it quotes values for a shell (`"..."` or `$'...'`), and a value whose
/// quoting cannot be decoded with certainty makes the read fail, so setup
/// never journals a value it could not restore byte for byte.
pub(crate) fn read_manager_environment() -> Result<BTreeMap<String, String>> {
    if let Some(output) = crate::setup_ibus::command_output(
        "busctl",
        &[
            "--user",
            "--json=short",
            "get-property",
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            "Environment",
        ],
    ) {
        return parse_manager_environment_json(&output).ok_or_else(|| {
            anyhow::anyhow!("the systemd user manager returned an environment setup could not parse; setup left it unchanged")
        });
    }
    let Some(output) =
        crate::setup_ibus::command_output("systemctl", &["--user", "show-environment"])
    else {
        bail!("could not read the systemd user environment (`systemctl --user show-environment` failed); the service may not reach this session");
    };
    parse_show_environment(&output).ok_or_else(|| {
        anyhow::anyhow!("the systemd user environment contains a value setup cannot read exactly; setup left it unchanged. Inspect `systemctl --user show-environment`")
    })
}

/// Decode `systemctl show-environment`: one `NAME=value` per line, the
/// value either bare, double-quoted with backslash escapes, or ANSI-C quoted
/// (`$'...'`) with C escapes, where systemd writes bytes outside printable
/// ASCII as escapes.
fn parse_show_environment(output: &str) -> Option<BTreeMap<String, String>> {
    output
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (name, value) = line.split_once('=')?;
            Some((name.to_owned(), decode_shell_quoted(value)?))
        })
        .collect()
}

fn decode_shell_quoted(value: &str) -> Option<String> {
    if let Some(inner) = value
        .strip_prefix("$'")
        .and_then(|rest| rest.strip_suffix('\''))
    {
        return decode_ansi_c(inner);
    }
    if let Some(inner) = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .filter(|_| value.len() >= 2)
    {
        let mut decoded = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                decoded.push(chars.next()?);
            } else if ch == '"' {
                return None;
            } else {
                decoded.push(ch);
            }
        }
        return Some(decoded);
    }
    // A bare value contains no quoting characters; anything else is a form
    // this parser does not know.
    (!value.contains(['\'', '"', '\\'])).then(|| value.to_owned())
}

fn decode_ansi_c(inner: &str) -> Option<String> {
    let bytes = inner.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    let hex = |digits: &[u8]| u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok();
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\'' {
            return None;
        }
        if byte != b'\\' {
            decoded.push(byte);
            index += 1;
            continue;
        }
        let escape = *bytes.get(index + 1)?;
        index += 2;
        match escape {
            b'a' => decoded.push(0x07),
            b'b' => decoded.push(0x08),
            b'f' => decoded.push(0x0c),
            b'n' => decoded.push(b'\n'),
            b'r' => decoded.push(b'\r'),
            b't' => decoded.push(b'\t'),
            b'v' => decoded.push(0x0b),
            b'\\' | b'\'' | b'"' | b'?' => decoded.push(escape),
            b'x' => {
                let digits = bytes.get(index..index + 2)?;
                decoded.push(u8::try_from(hex(digits)?).ok()?);
                index += 2;
            }
            b'0'..=b'7' => {
                let digits = bytes.get(index - 1..index + 2)?;
                if !digits.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
                    return None;
                }
                let value = digits
                    .iter()
                    .fold(0u32, |value, digit| value * 8 + u32::from(digit - b'0'));
                decoded.push(u8::try_from(value).ok()?);
                index += 2;
            }
            b'u' | b'U' => {
                let width = if escape == b'u' { 4 } else { 8 };
                let digits = bytes.get(index..index + width)?;
                let ch = char::from_u32(hex(digits)?)?;
                let mut buffer = [0; 4];
                decoded.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
                index += width;
            }
            _ => return None,
        }
    }
    String::from_utf8(decoded).ok()
}

fn parse_manager_environment_json(output: &str) -> Option<BTreeMap<String, String>> {
    let value: serde_json::Value = serde_json::from_str(output).ok()?;
    if value.get("type")?.as_str()? != "as" {
        return None;
    }
    value
        .get("data")?
        .as_array()?
        .iter()
        .map(|entry| {
            let (name, value) = entry.as_str()?.split_once('=')?;
            Some((name.to_owned(), value.to_owned()))
        })
        .collect()
}

/// Decide what to import and remove. `session` is this process's value of a
/// variable; nothing is decided without a Wayland or X11 display, because
/// then setup is not running inside the graphical session it would describe.
pub(crate) fn environment_changes(
    session: impl Fn(&str) -> Option<String>,
    manager: &BTreeMap<String, String>,
) -> Option<EnvironmentChanges> {
    let has_display = |name| session(name).is_some_and(|value| !value.is_empty());
    if !has_display("WAYLAND_DISPLAY") && !has_display("DISPLAY") {
        return None;
    }
    let mut changes = EnvironmentChanges::default();
    for name in SESSION_VARIABLES {
        if let Some(value) = session(name).filter(|value| !value.is_empty()) {
            if manager.get(name) != Some(&value) {
                changes.import.push(name);
            }
        }
    }
    for name in SESSION_SPECIFIC_VARIABLES {
        if session(name).is_none_or(|value| value.is_empty()) && manager.contains_key(name) {
            changes.unset.push(name);
        }
    }
    for name in REPLACE_ON_ABSENCE_VARIABLES {
        if session(name).is_none_or(|value| value.is_empty())
            && manager.contains_key(name)
            && !changes.unset.contains(&name)
        {
            changes.unset.push(name);
        }
    }
    Some(changes)
}

fn environment_changes_with_preferences(
    session: impl Fn(&str) -> Option<String>,
    manager: &BTreeMap<String, String>,
    preferences: &BTreeMap<String, String>,
) -> Result<Option<EnvironmentChanges>> {
    let mut effective_settings = BTreeMap::new();
    for name in PERSISTENT_SESSION_SETTING_VARIABLES {
        if let Some(value) = session_value_with_preferences(name, &session, preferences) {
            effective_settings.insert(name.to_owned(), value);
        }
    }
    // Saved optional preferences have already been sanitized. Values supplied
    // by the current session remain explicit operator input and are validated.
    validate_persistent_session_settings(&effective_settings)?;
    Ok(environment_changes(
        |name| {
            effective_settings
                .get(name)
                .cloned()
                .or_else(|| session(name))
        },
        manager,
    ))
}

fn session_value(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

pub(crate) fn in_graphical_session() -> bool {
    session_value("WAYLAND_DISPLAY").is_some() || session_value("DISPLAY").is_some()
}

fn has_unconfirmed_direct_libei_socket(
    session_socket: Option<&str>,
    manager: &BTreeMap<String, String>,
) -> bool {
    session_socket.is_none() && manager.contains_key("LIBEI_SOCKET")
}

/// The environment change setup is about to make, with each affected
/// variable's previous manager value (`None`: it was unset), so the change
/// can be journaled before it is made and reversed exactly.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EnvironmentPlan {
    changes: EnvironmentChanges,
    pub(crate) previous: BTreeMap<String, Option<String>>,
}

/// Work out the change `sync_session_environment` would make, refusing in
/// the cases where making it is unsafe. Changes nothing. `None` means there
/// is nothing to change (or no graphical session to describe).
pub(crate) fn plan_session_environment() -> Result<Option<EnvironmentPlan>> {
    if !in_graphical_session() {
        println!("Setup is not running inside a Wayland or X11 session (neither WAYLAND_DISPLAY nor DISPLAY is set), so it left the systemd user environment unchanged.");
        return Ok(None);
    }
    let manager = read_manager_environment()?;
    let preferences = read_session_settings_for_planning();
    if has_unconfirmed_direct_libei_socket(session_value("LIBEI_SOCKET").as_deref(), &manager) {
        bail!("the systemd user manager has an explicit LIBEI_SOCKET, but this setup session does not. WayExpand preserved that setting; set LIBEI_SOCKET in this session to confirm it or remove it deliberately with `systemctl --user unset-environment LIBEI_SOCKET` before setup. This prevents setup and the service from silently selecting different EIS endpoints");
    }
    let Some(changes) =
        environment_changes_with_preferences(session_value, &manager, &preferences)?
    else {
        return Ok(None);
    };
    if changes.is_empty() {
        return Ok(None);
    }
    if graphical_session_count_for_current_user()? > 1 {
        bail!("more than one graphical session is active for this user; systemd --user has one shared environment, so setup left it unchanged. Log out other graphical sessions and retry, or configure a per-session service instance.");
    }
    let previous = changes
        .import
        .iter()
        .chain(&changes.unset)
        .map(|name| ((*name).to_owned(), manager.get(*name).cloned()))
        .collect();
    Ok(Some(EnvironmentPlan { changes, previous }))
}

/// Make the planned change. On a failure, the part already made is undone
/// before returning the error.
pub(crate) fn apply_environment_plan(plan: &EnvironmentPlan) -> Result<()> {
    let changes = &plan.changes;
    if !changes.import.is_empty() {
        let mut arguments = vec!["--user", "import-environment"];
        arguments.extend(changes.import.iter().copied());
        if !crate::setup::run_setup_command("systemctl", &arguments)?.success() {
            if !restore_manager_values(&plan.previous) {
                bail!("systemd rejected session environment import and rollback also failed; inspect `systemctl --user show-environment` before retrying");
            }
            bail!("could not give the systemd user manager this session's environment; no service was started");
        }
        println!(
            "Gave the WayExpand service this session's {} (systemctl --user import-environment).",
            changes.import.join(", ")
        );
    }
    if !changes.unset.is_empty() {
        let mut arguments = vec!["--user", "unset-environment"];
        arguments.extend(changes.unset.iter().copied());
        if !crate::setup::run_setup_command("systemctl", &arguments)?.success() {
            if !restore_manager_values(&plan.previous) {
                bail!("could not remove stale session variables, and rollback of imported variables also failed; the systemd user environment may be partially changed. Restore it with `systemctl --user show-environment` and restart setup");
            }
            bail!("could not remove another session's compositor variables from the systemd user environment; no service was started");
        }
        println!(
            "Removed {} from the systemd user environment: this session does not set {}, so it belongs to another desktop session.",
            changes.unset.join(", "),
            if changes.unset.len() == 1 { "it" } else { "them" }
        );
    }
    if crate::diagnostics::persistent_environment_line(
        wayexpand_backend_selection::probe_capabilities().compositor,
    )
    .is_some()
    {
        println!("To refresh these session variables automatically at each graphical login, run `wayexpand setup --persist-session-environment`. This installs a reversible user autostart entry; remove it with `wayexpand setup --remove-session-integration`.");
    }
    Ok(())
}

/// Bring the manager's environment in line with this session's, for the
/// variables above only, and say whether anything changed.
pub(crate) fn sync_session_environment() -> Result<bool> {
    let Some(plan) = plan_session_environment()? else {
        return Ok(false);
    };
    apply_environment_plan(&plan)?;
    Ok(true)
}

/// `systemd --user` is shared by every graphical login for a UID. Changing
/// compositor variables while two sessions are active can redirect services
/// belonging to the other session, so do not guess which one owns the manager.
fn graphical_session_count_for_current_user() -> Result<usize> {
    let Some(username) = env::var("USER").ok().filter(|value| !value.is_empty()) else {
        bail!("could not identify the current user to check graphical sessions; left the shared systemd user environment unchanged");
    };
    let Some(list) = crate::setup_ibus::command_output(
        "loginctl",
        &["list-sessions", "--no-legend", "--no-pager"],
    ) else {
        bail!("could not inspect graphical sessions with loginctl; left the shared systemd user environment unchanged");
    };
    let sessions = list
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let id = fields.next()?;
            let _uid = fields.next()?;
            let owner = fields.next()?;
            (owner == username).then_some(id)
        })
        .collect::<Vec<_>>();
    let mut graphical = 0;
    for id in sessions {
        let Some(kind) = crate::setup_ibus::command_output(
            "loginctl",
            &["show-session", id, "--property=Type", "--value"],
        ) else {
            bail!("could not inspect session {id} with loginctl; left the shared systemd user environment unchanged");
        };
        graphical += usize::from(matches!(kind.trim(), "wayland" | "x11"));
    }
    Ok(graphical)
}

#[cfg(test)]
fn graphical_session_count(
    list: &str,
    username: &str,
    mut session_type: impl FnMut(&str) -> Option<String>,
) -> usize {
    list.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let id = fields.next()?;
            let _uid = fields.next()?;
            let owner = fields.next()?;
            (owner == username).then_some(id)
        })
        .filter(|id| session_type(id).is_some_and(|kind| matches!(kind.trim(), "wayland" | "x11")))
        .count()
}

/// Put each variable back to its recorded manager value: import the exact
/// value through the child environment (never systemd's escaped display
/// form), or unset a variable that was unset before.
pub(crate) fn restore_manager_values(previous: &BTreeMap<String, Option<String>>) -> bool {
    let mut success = true;
    for (name, value) in previous {
        let ok = match value {
            Some(value) => crate::setup::run_setup_command_with_env(
                "systemctl",
                &["--user", "import-environment", name],
                &[(name, value)],
            ),
            None => {
                crate::setup::run_setup_command("systemctl", &["--user", "unset-environment", name])
            }
        }
        .is_ok_and(|status| status.success());
        success &= ok;
    }
    success
}

const SESSION_AUTOSTART_MARKER: &str =
    "# Managed by WayExpand; remove with `wayexpand setup --remove-session-integration`.";

fn session_autostart_path() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|path| !path.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })?;
    base.is_absolute()
        .then(|| base.join("autostart/wayexpand-session-environment.desktop"))
}

fn desktop_cli_executable() -> Result<PathBuf> {
    let running = env::current_exe()?;
    let running_canonical = fs::canonicalize(&running).unwrap_or_else(|_| running.clone());
    let candidates = [
        env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin/wayexpand")),
        Some(PathBuf::from("/usr/bin/wayexpand")),
        Some(PathBuf::from("/usr/local/bin/wayexpand")),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.is_file()
            && fs::canonicalize(&candidate).is_ok_and(|resolved| resolved == running_canonical)
        {
            // Keep a stable installer symlink such as ~/.local/bin/wayexpand
            // intact so the login entry follows upgrades.
            return Ok(candidate);
        }
    }
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            let candidate = directory.join("wayexpand");
            if candidate.is_file()
                && fs::canonicalize(&candidate).is_ok_and(|resolved| resolved == running_canonical)
            {
                return Ok(candidate);
            }
        }
    }
    if running.file_name().is_some_and(|name| name == "wayexpand") {
        return Ok(running);
    }
    bail!("could not find the installed `wayexpand` CLI to create the session integration")
}

/// The installed `wayexpand-gui` beside this CLI, by its stable installer
/// path when one exists (see `wayexpand_core::stable_gui_executable`).
pub(crate) fn desktop_gui_executable() -> Option<PathBuf> {
    let running = env::current_exe().ok()?;
    let running = fs::canonicalize(&running).unwrap_or(running);
    let sibling = running.parent()?.join("wayexpand-gui");
    sibling
        .is_file()
        .then(|| wayexpand_core::stable_gui_executable(&sibling))
}

fn desktop_exec_quote(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

/// Install a reversible XDG autostart entry. The user opts in explicitly;
/// every new graphical login then synchronizes this session's manager env and
/// restarts an already-running WayExpand route so the service sees the new
/// compositor sockets.
pub(crate) fn install_session_autostart() -> Result<PathBuf> {
    let path = session_autostart_path().ok_or_else(|| {
        anyhow::anyhow!("could not resolve the user's absolute XDG config directory")
    })?;
    let executable = desktop_cli_executable()?;
    write_session_autostart(&path, &executable)
}

fn write_session_autostart(path: &Path, executable: &Path) -> Result<PathBuf> {
    let settings_path = session_settings_path().ok_or_else(|| {
        anyhow::anyhow!("could not resolve the user's absolute XDG config directory")
    })?;
    write_session_autostart_at(path, executable, &settings_path, |name| env::var(name).ok())
}

fn write_session_autostart_at(
    path: &Path,
    executable: &Path,
    settings_path: &Path,
    current_session: impl Fn(&str) -> Option<String>,
) -> Result<PathBuf> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() {
        let existing = fs::read_to_string(path)?;
        if !existing.contains(SESSION_AUTOSTART_MARKER) {
            bail!(
                "{} already exists and is not managed by WayExpand; leaving it untouched",
                path.display()
            );
        }
    }
    let executable = executable
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("the WayExpand executable path is not valid UTF-8"))?;
    if executable.chars().any(char::is_control) {
        bail!("the WayExpand executable path contains control characters and cannot be written safely to a desktop entry");
    }
    let settings_existed = settings_path.exists();
    let previous_settings = read_persistent_session_settings_at(settings_path)?;
    let saved_settings = persist_session_settings_at(settings_path, current_session)?;
    let contents = format!(
        "[Desktop Entry]\nType=Application\nName=WayExpand session environment\nComment=Refresh WayExpand's compositor connection at login\nX-GNOME-Autostart-enabled=true\n{SESSION_AUTOSTART_MARKER}\nExec={} setup --sync-session\nTerminal=false\n",
        desktop_exec_quote(executable)
    );
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = path.with_extension(format!("desktop.tmp.{}.{}", std::process::id(), nonce));
    let write_entry = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(contents.as_bytes())?;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o644))?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if let Err(error) = write_entry {
        let _ = fs::remove_file(&temporary);
        let restore = if settings_existed {
            write_persistent_session_settings_at(settings_path, &previous_settings)
        } else {
            match fs::remove_file(settings_path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            }
        };
        if let Err(restore_error) = restore {
            bail!("could not install the session login entry ({error:#}); restoring saved session preferences also failed ({restore_error:#})");
        }
        return Err(error);
    }
    if let Err(error) = sync_session_autostart_directory(path) {
        // The new entry is already visible. Keep the matching preference
        // snapshot rather than rolling it back into a possibly orphaned login
        // helper; report the durability uncertainty explicitly.
        bail!("the login entry and its session preferences were replaced, but their directory change could not be confirmed durable ({error:#}); rerun setup --persist-session-environment to verify it");
    }
    println!("Saved {saved_settings} explicit keyboard-layout and experimental-route settings for future logins.");
    Ok(path.to_path_buf())
}

pub(crate) fn remove_session_autostart() -> Result<bool> {
    let Some(path) = session_autostart_path() else {
        return Ok(false);
    };
    if !path.exists() {
        return Ok(false);
    }
    remove_session_autostart_at(&path)
}

fn remove_session_autostart_at(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let existing = fs::read_to_string(path)?;
    if !existing.contains(SESSION_AUTOSTART_MARKER) {
        bail!(
            "{} is not managed by WayExpand; leaving it untouched",
            path.display()
        );
    }
    fs::remove_file(path)?;
    sync_session_autostart_directory(path).context(
        "the login entry was removed, but the directory could not confirm that change is durable",
    )?;
    Ok(true)
}

fn sync_session_autostart_directory(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("login integration path has no parent directory"))?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

/// What the login integration does with the selected route after giving
/// the manager this session's environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LoginRouteAction {
    /// No route is enabled; nothing was selected.
    NoneSelected,
    /// More than one route is enabled; do not guess which one was meant.
    Ambiguous,
    /// Running with an environment that just changed: restart it.
    Restart(Topology),
    /// The selected unit is enabled but inactive in this graphical login.
    /// Enabled state records the user's chosen route; an inactive unit may
    /// simply mean the compositor did not start `graphical-session.target`.
    Start(Topology),
    /// It failed, typically by starting before the session's variables were
    /// available and exhausting its retries: start it again.
    Recover(Topology),
    /// Healthy, starting, or deliberately stopped: leave it alone.
    Leave(Topology, String),
}

/// Choose the action from each topology unit's (UnitFileState,
/// ActiveState) and whether the evdev scope drop-in exists. Only the one
/// route the person selected is ever started.
pub(crate) fn login_route_action(
    states: &[(&'static str, String, String)],
    evdev_scoped: bool,
    ibus_engine_selected: bool,
    environment_changed: bool,
) -> LoginRouteAction {
    let enabled = states
        .iter()
        .filter(|(_, unit_file_state, _)| {
            matches!(unit_file_state.as_str(), "enabled" | "enabled-runtime")
        })
        .map(|(unit, _, _)| *unit)
        .collect::<Vec<_>>();
    let topology = match crate::route_topology::select(&enabled, evdev_scoped, ibus_engine_selected)
    {
        Selection::None => return LoginRouteAction::NoneSelected,
        Selection::Ambiguous => return LoginRouteAction::Ambiguous,
        Selection::One(topology) => topology,
    };
    let Some(unit) = topology.unit() else {
        return LoginRouteAction::Leave(topology, "desktop-managed".into());
    };
    let active_state = states
        .iter()
        .find(|(candidate, _, _)| *candidate == unit)
        .map(|(_, _, active)| active.as_str())
        .unwrap_or_default();
    match active_state {
        "active" if environment_changed => LoginRouteAction::Restart(topology),
        "failed" => LoginRouteAction::Recover(topology),
        "inactive" => LoginRouteAction::Start(topology),
        other => LoginRouteAction::Leave(topology, other.to_owned()),
    }
}

pub(crate) fn capture_route_states() -> Result<Vec<(&'static str, String, String)>> {
    crate::route_topology::TOPOLOGY_UNITS
        .iter()
        .map(|unit| {
            let output = crate::setup_ibus::command_output(
                "systemctl",
                &[
                    "--user",
                    "show",
                    unit,
                    "--property=UnitFileState",
                    "--property=ActiveState",
                ],
            )
            .ok_or_else(|| anyhow::anyhow!("could not inspect {unit}"))?;
            let field = |name: &str| {
                output
                    .lines()
                    .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
                    .unwrap_or_default()
                    .to_owned()
            };
            Ok((*unit, field("UnitFileState"), field("ActiveState")))
        })
        .collect()
}

/// `wayexpand setup --sync-session`, run by the login integration: give the
/// manager this session's environment, then make sure the selected route is
/// running with it. The outcome is recorded for
/// `--session-integration-status`.
pub(crate) fn sync_session_and_restart() -> Result<()> {
    let result = crate::setup_transaction::acquire_setup_lock().and_then(|lock| {
        // A setup run killed earlier is finished first, so the route chosen
        // below is the one the person had, not a half-switched one.
        crate::setup_transaction::recover_interrupted_for_session_refresh(&lock)?;
        sync_session_and_recover()
    });
    record_login_sync(match &result {
        Ok(outcome) => *outcome,
        Err(_) => LoginOutcome::Failed,
    });
    result.map(|_| ())
}

/// What a login refresh achieved. A ready service or healthy desktop-managed
/// IBus engine proves its route is configured and connected; neither claims
/// that a real application accepted an expansion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoginOutcome {
    /// The selected route's daemon is this build, has loaded the
    /// configuration and has an output route.
    ServiceReady,
    /// IBus has no companion unit; its engine is registered, selected, live,
    /// and using the expected healthy configuration.
    IbusEngineReady,
    /// A route was started or left running, but its daemon did not become
    /// ready in time.
    ServiceNotReady,
    /// Not run inside a graphical session.
    NoGraphicalSession,
    /// No WayExpand route is enabled.
    NoRouteEnabled,
    /// The refresh itself failed.
    Failed,
    /// Recorded by an older version, which noted only success.
    LegacySucceeded,
}

impl LoginOutcome {
    fn record_word(self) -> &'static str {
        match self {
            Self::ServiceReady => "service_ready",
            Self::IbusEngineReady => "ibus_engine_ready",
            Self::ServiceNotReady => "service_not_ready",
            Self::NoGraphicalSession => "no_graphical_session",
            Self::NoRouteEnabled => "no_route_enabled",
            Self::Failed => "failed",
            Self::LegacySucceeded => "succeeded",
        }
    }

    fn from_record_word(word: &str) -> Option<Self> {
        Some(match word {
            "service_ready" => Self::ServiceReady,
            "ibus_engine_ready" => Self::IbusEngineReady,
            "service_not_ready" => Self::ServiceNotReady,
            "no_graphical_session" => Self::NoGraphicalSession,
            "no_route_enabled" => Self::NoRouteEnabled,
            "failed" => Self::Failed,
            "succeeded" => Self::LegacySucceeded,
            _ => return None,
        })
    }

    fn describe(self) -> &'static str {
        match self {
            Self::ServiceReady => "ran; the WayExpand service was ready (this build, configuration loaded, output available)",
            Self::IbusEngineReady => "ran; the desktop-managed IBus engine was selected and healthy (application insertion was not tested)",
            Self::ServiceNotReady => "ran, but the WayExpand route did not become ready",
            Self::NoGraphicalSession => "ran outside a graphical session and did nothing",
            Self::NoRouteEnabled => "ran, but no WayExpand route is enabled",
            Self::Failed => "failed",
            Self::LegacySucceeded => "ran (recorded by an older version, which did not check the service)",
        }
    }
}

/// Wait for the selected topology's daemon to pass the same readiness
/// checks setup applies to that route (source, backend, build, route and
/// configuration, or the companion checks), allowing time for a desktop
/// permission prompt. A daemon serving another route never satisfies them.
fn wait_for_login_route(topology: Topology) -> Result<LoginOutcome> {
    let mut check = crate::route_topology::ReadinessCheck::for_topology(topology)?;
    let unit = topology.unit();
    let outcome = wait_for_readiness(|| {
        if unit.is_some_and(unit_failed) {
            return ReadinessPoll::GaveUp("the service exited".to_owned());
        }
        match crate::doctor::status::read_daemon_status() {
            Ok(response) => check.poll(Some(&response)),
            Err(_) => check.poll(None),
        }
    })?;
    Ok(match outcome {
        Ok(()) if topology == Topology::IbusOnly => {
            println!("The WayExpand IBus engine is selected and healthy. Application insertion is not tested at login; try an expansion in a normal text field.");
            LoginOutcome::IbusEngineReady
        }
        Ok(()) => {
            println!("{} is ready.", topology.describe());
            LoginOutcome::ServiceReady
        }
        Err(reason) => {
            println!(
                "{} did not become ready: {reason}; run `wayexpand status`.",
                topology.describe()
            );
            LoginOutcome::ServiceNotReady
        }
    })
}

fn sync_session_and_recover() -> Result<LoginOutcome> {
    if !in_graphical_session() {
        println!("Not running inside a Wayland or X11 session; nothing to refresh.");
        return Ok(LoginOutcome::NoGraphicalSession);
    }
    let changed = sync_session_environment()?;
    let topology = match login_route_action(
        &capture_route_states()?,
        crate::route_topology::evdev_scoped(),
        wayexpand_backend_ibus::global_engine_selected(),
        changed,
    ) {
        LoginRouteAction::NoneSelected => {
            println!("No WayExpand route is enabled, so none was started.");
            return Ok(LoginOutcome::NoRouteEnabled);
        }
        LoginRouteAction::Ambiguous => {
            bail!("more than one WayExpand route is enabled, so the login integration started none of them; run `wayexpand setup` to choose one");
        }
        LoginRouteAction::Restart(topology) => {
            let unit = topology.unit().expect("service topology has a unit");
            if !crate::setup::run_setup_command("systemctl", &["--user", "restart", unit])?
                .success()
            {
                bail!("session variables were synchronized, but {unit} could not be restarted; run `wayexpand status` and restart that service manually");
            }
            println!("Restarted {unit} with this session's environment.");
            topology
        }
        LoginRouteAction::Recover(topology) => {
            let unit = topology.unit().expect("service topology has a unit");
            // reset-failed clears the start-limit counter that a unit which
            // started too early in the login has exhausted.
            let _ = crate::setup::run_setup_command("systemctl", &["--user", "reset-failed", unit]);
            if !crate::setup::run_setup_command("systemctl", &["--user", "start", unit])?.success()
            {
                bail!("{unit} had failed and could not be started again; check `journalctl --user -u {unit}`");
            }
            println!("Started {unit} again: it had failed before this session's environment was available.");
            topology
        }
        LoginRouteAction::Start(topology) => {
            let unit = topology.unit().expect("service topology has a unit");
            if !crate::setup::run_setup_command("systemctl", &["--user", "start", unit])?.success()
            {
                bail!("{unit} is enabled for this graphical session but could not be started; run `wayexpand status` for the next action");
            }
            println!("Started {unit}, the selected route for this graphical login.");
            topology
        }
        LoginRouteAction::Leave(topology, state) => {
            if topology == Topology::IbusOnly {
                println!("IBus is managed by the desktop; checking its selected engine without changing your input source.");
            } else {
                println!("{} is {state}; left it as it is.", topology.unit().unwrap());
            }
            if topology != Topology::IbusOnly && state != "active" && state != "activating" {
                // Unknown transitional states are not restarted speculatively.
                return Ok(LoginOutcome::ServiceNotReady);
            }
            topology
        }
    };
    wait_for_login_route(topology)
}

fn state_directory() -> Option<PathBuf> {
    let state = env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(state.join("wayexpand"))
}

fn login_sync_record_path() -> Option<PathBuf> {
    state_directory().map(|directory| directory.join("login-integration-last-run"))
}

/// Record when the login integration last ran and what it achieved.
/// Best effort: a failure to record must not fail the login step.
fn record_login_sync(outcome: LoginOutcome) {
    let Some(path) = login_sync_record_path() else {
        return;
    };
    let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
        return;
    };
    if let Some(directory) = path.parent() {
        use std::os::unix::fs::DirBuilderExt;
        let _ = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory);
    }
    let _ = fs::write(
        &path,
        format!("{} {}\n", now.as_secs(), outcome.record_word()),
    );
}

/// Whether this session runs XDG autostart entries, and how that is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AutostartSupport {
    Processed(&'static str),
    NotDetected,
}

/// Desktops whose session manager runs `~/.config/autostart` entries
/// itself. Standalone compositors (Sway, Hyprland, niri, labwc, Wayfire)
/// do not, unless something starts systemd's xdg-desktop-autostart.target.
const XDG_AUTOSTART_DESKTOPS: [&str; 8] = [
    "GNOME",
    "KDE",
    "XFCE",
    "X-Cinnamon",
    "Cinnamon",
    "MATE",
    "LXQt",
    "Budgie",
];

pub(crate) fn autostart_support(
    current_desktop: Option<&str>,
    autostart_target_active: bool,
) -> AutostartSupport {
    if autostart_target_active {
        return AutostartSupport::Processed(
            "systemd's xdg-desktop-autostart.target is active in this session",
        );
    }
    let known = current_desktop.is_some_and(|desktops| {
        desktops
            .split(':')
            .any(|desktop| XDG_AUTOSTART_DESKTOPS.contains(&desktop))
    });
    if known {
        AutostartSupport::Processed("this desktop's session manager runs XDG autostart entries")
    } else {
        AutostartSupport::NotDetected
    }
}

fn current_autostart_support() -> AutostartSupport {
    let target_active = crate::setup_ibus::command_output(
        "systemctl",
        &["--user", "is-active", "xdg-desktop-autostart.target"],
    )
    .is_some_and(|output| output.trim() == "active");
    autostart_support(
        env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
        target_active,
    )
}

/// The line that runs the login integration from a standalone compositor's
/// own startup configuration, for sessions that do not run XDG autostart.
pub(crate) fn compositor_startup_line(
    compositor: wayexpand_backend_selection::Compositor,
    cli: &str,
) -> Option<String> {
    use wayexpand_backend_selection::Compositor;
    Some(match compositor {
        Compositor::Sway => format!("in ~/.config/sway/config:  exec {cli} setup --sync-session"),
        Compositor::Hyprland => {
            format!("in ~/.config/hypr/hyprland.conf:  exec-once = {cli} setup --sync-session")
        }
        Compositor::Niri => format!(
            "in ~/.config/niri/config.kdl:  spawn-at-startup \"{cli}\" \"setup\" \"--sync-session\""
        ),
        Compositor::Labwc => format!("in ~/.config/labwc/autostart:  {cli} setup --sync-session &"),
        Compositor::Wayfire => {
            format!("in ~/.config/wayfire.ini under [autostart]:  wayexpand = {cli} setup --sync-session")
        }
        _ => return None,
    })
}

/// Explain whether the installed entry will run at the next login.
pub(crate) fn print_autostart_reach() {
    match current_autostart_support() {
        AutostartSupport::Processed(reason) => {
            println!("This session should run it at login: {reason}. `wayexpand setup --session-integration-status` confirms it after your next login.");
        }
        AutostartSupport::NotDetected => {
            println!("This session does not appear to run XDG autostart entries, so the entry may never run.");
            let cli = desktop_cli_executable()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|_| "wayexpand".to_owned());
            match compositor_startup_line(
                wayexpand_backend_selection::probe_capabilities().compositor,
                &cli,
            ) {
                Some(line) => println!(
                    "Add this to your compositor's startup configuration instead (WayExpand does not edit it for you):\n  {line}"
                ),
                None => println!("Run `wayexpand setup --sync-session` from your session's startup configuration instead."),
            }
        }
    }
}

/// The login integration's state, as `--session-integration-status`
/// reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoginIntegrationStatus {
    pub(crate) installed: bool,
    /// Unix time and outcome of the last recorded run.
    pub(crate) last_run: Option<(u64, LoginOutcome)>,
    /// Unix time the entry was installed (its modification time).
    pub(crate) installed_at: Option<u64>,
}

impl LoginIntegrationStatus {
    /// Persistence is verified once a run after installation found the
    /// service ready. A run that only executed proves nothing about
    /// expansion working after login.
    pub(crate) fn verified(&self) -> bool {
        self.installed
            && matches!(
                (self.last_run, self.installed_at),
                (Some((ran, LoginOutcome::ServiceReady | LoginOutcome::IbusEngineReady)), Some(at)) if ran >= at
            )
    }
}

pub(crate) fn parse_login_sync_record(record: &str) -> Option<(u64, LoginOutcome)> {
    let mut fields = record.split_whitespace();
    let time = fields.next()?.parse().ok()?;
    Some((time, LoginOutcome::from_record_word(fields.next()?)?))
}

fn login_integration_status() -> LoginIntegrationStatus {
    let entry = session_autostart_path().filter(|path| {
        fs::read_to_string(path).is_ok_and(|text| text.contains(SESSION_AUTOSTART_MARKER))
    });
    let installed_at = entry
        .as_ref()
        .and_then(|path| fs::metadata(path).ok()?.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs());
    let last_run = login_sync_record_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|record| parse_login_sync_record(&record));
    LoginIntegrationStatus {
        installed: entry.is_some(),
        last_run,
        installed_at,
    }
}

pub(crate) fn print_login_integration_status() {
    let status = login_integration_status();
    println!("Installed: {}", if status.installed { "yes" } else { "no" });
    match status.last_run {
        None => println!("Executed: never observed"),
        Some((time, outcome)) => {
            let ago = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|now| now.as_secs().saturating_sub(time))
                .unwrap_or(0);
            println!(
                "Executed: {} ({} minutes ago)",
                outcome.describe(),
                ago / 60
            );
        }
    }
    println!(
        "Service ready after login: {}",
        if status.verified() {
            "verified (a run after installation found this build serving with its configuration and output)"
        } else {
            "unverified"
        }
    );
    // Nothing at login types into an application, so this is never
    // claimed here.
    println!("Expansion verified: not checked at login; type a snippet, or run `wayexpand doctor --certify`");
    if status.installed && !status.verified() {
        print_autostart_reach();
    }
}

const AUTHORIZATION_REASON: &str =
    "waiting for the desktop-controlled typing connection; approve the permission prompt if one appears";

/// What the daemon's status says about the route setup just started.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RouteReadiness {
    /// Connected and able to consider a replacement in the current context.
    Ready { matching_note: Option<String> },
    /// The route is healthy, but an application-scoped route needs a
    /// compatible application before the user can run the first test.
    AwaitingCompatibleApplication { reason: String },
    /// Capture is connected, but setup cannot honestly call this route ready.
    ConnectedButBlocked { reason: String, remediation: String },
    /// Not there yet; `reason` names what is missing.
    Waiting {
        reason: String,
        authorization_required: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExpectedSetupRoute {
    pub(crate) source: String,
    pub(crate) route_id: String,
    pub(crate) backend: String,
    pub(crate) config_path: PathBuf,
    pub(crate) build_commit: String,
    pub(crate) build_version: String,
}

/// Check the identity and technical readiness of the route immediately
/// before setup commits it. Matching may be temporarily unavailable because
/// the setup window is outside an application scope; that does not change
/// which route is running.
pub(crate) fn committed_route_matches(
    status: &DaemonStatus,
    expected: &ExpectedSetupRoute,
) -> bool {
    if status.status_schema() != Some(CONTROL_STATUS_SCHEMA)
        || !crate::doctor::status::build_identities_match(
            status.field("daemon_commit"),
            status.field("daemon_version"),
            &expected.build_commit,
            &expected.build_version,
        )
        || status.field("source") != Some(expected.source.as_str())
        || status.field("route_id") != Some(expected.route_id.as_str())
        || status.field("backend") != Some(expected.backend.as_str())
        || status.field("state") != Some("connected")
        || status.bool_field("backend_policy_blocked") != Some(false)
        || status.field("config_state") != Some("ok")
        || status.bool_field("route_available") != Some(true)
        || status
            .u64_field("config_generation")
            .is_none_or(|generation| generation == 0)
        || status
            .u64_field("config_loaded_at_unix")
            .is_none_or(|loaded_at| loaded_at == 0)
    {
        return false;
    }

    let expected_path = escape_status_value(&expected.config_path.to_string_lossy());
    status.field("config_active_path") == Some(expected_path.as_str())
}

fn escape_status_value(value: &str) -> String {
    value.chars().flat_map(char::escape_default).collect()
}

/// Judge a status snapshot. `expected_source` is the capture the started
/// unit runs (`input-method` or `evdev`).
pub(crate) fn assess_route_status(
    status: &DaemonStatus,
    expected: &ExpectedSetupRoute,
) -> RouteReadiness {
    let waiting = |reason: &str| RouteReadiness::Waiting {
        reason: reason.to_owned(),
        authorization_required: false,
    };
    let waiting_for_authorization = || RouteReadiness::Waiting {
        reason: AUTHORIZATION_REASON.to_owned(),
        authorization_required: true,
    };
    if status.status_schema() != Some(CONTROL_STATUS_SCHEMA)
        || !crate::doctor::status::build_identities_match(
            status.field("daemon_commit"),
            status.field("daemon_version"),
            &expected.build_commit,
            &expected.build_version,
        )
    {
        return waiting("the running daemon is not this WayExpand build");
    }
    if status.field("source") != Some(expected.source.as_str()) {
        return waiting(&format!(
            "the daemon is not capturing through {}",
            expected.source
        ));
    }
    if status.field("route_id") != Some(expected.route_id.as_str()) {
        return waiting(&format!(
            "the daemon selected route {}, expected {}",
            status.field("route_id").unwrap_or("unknown"),
            expected.route_id
        ));
    }
    if status.field("backend") != Some(expected.backend.as_str()) {
        return waiting(&format!(
            "the daemon selected backend {}, expected {}",
            status.field("backend").unwrap_or("unknown"),
            expected.backend
        ));
    }
    match status.field("state") {
        Some("connected") => {}
        Some("authorization_required" | "waiting_for_authorization") => {
            return waiting_for_authorization();
        }
        _ => return waiting("the capture connection is not established"),
    }
    if status.bool_field("backend_policy_blocked") == Some(true) {
        return waiting("organization policy blocks this route");
    }
    if status.field("config_state") != Some("ok") {
        return waiting("the daemon could not load the configuration");
    }
    if status
        .u64_field("config_generation")
        .is_none_or(|value| value == 0)
        || status
            .u64_field("config_loaded_at_unix")
            .is_none_or(|value| value == 0)
    {
        return waiting("the daemon did not publish a loaded configuration generation");
    }
    let expected_path = escape_status_value(&expected.config_path.to_string_lossy());
    if status.field("config_active_path") != Some(expected_path.as_str()) {
        return waiting(&format!(
            "the daemon loaded configuration {}, expected {}",
            status.field("config_active_path").unwrap_or("unknown"),
            expected.config_path.display()
        ));
    }
    // The daemon's top-level `state` describes capture and can remain
    // `connected` while libei is still establishing output through the
    // RemoteDesktop portal. Output connection progress is published
    // separately; treat an active libei connection attempt as a possible
    // permission prompt so setup does not time out before the portal's
    // bounded 30-second request completes.
    if status_awaits_authorization(status) {
        return waiting_for_authorization();
    }
    if status.bool_field("route_available") != Some(true) {
        return waiting(match status.field("matching_unavailable_reason") {
            Some("keyboard_layout_unavailable") => "the keyboard layout is unavailable",
            _ => "no output route for replacements is available",
        });
    }
    match status.field("matching_unavailable_reason") {
        Some("none") if status.bool_field("matching_available") == Some(true) => {
            RouteReadiness::Ready {
                matching_note: None,
            }
        }
        None | Some("none") => RouteReadiness::ConnectedButBlocked {
            reason: "the daemon did not publish a complete matching-readiness result".into(),
            remediation: "restart WayExpand and check `wayexpand status --json`".into(),
        },
        Some("application_scope_unknown") => RouteReadiness::AwaitingCompatibleApplication {
            reason: "the focused application's identity is not available".into(),
        },
        Some("application_scope_denied") => RouteReadiness::AwaitingCompatibleApplication {
            reason: "the focused application is outside the configured application scope".into(),
        },
        Some("profile_assignments_unavailable") => RouteReadiness::ConnectedButBlocked {
            reason: "the application profile assignment file cannot be read, so matching is paused in every application".into(),
            remediation: "run `wayexpand profile reset-assignments`, then retry setup".into(),
        },
        Some("paused") => RouteReadiness::ConnectedButBlocked {
            reason: "WayExpand is paused".into(),
            remediation: "run `wayexpand resume`, then retry setup".into(),
        },
        Some("replacement_not_admitted") => RouteReadiness::ConnectedButBlocked {
            reason: "the active safety policy does not admit replacement on this route".into(),
            remediation: "review `wayexpand status` and choose a supported safe route or policy"
                .into(),
        },
        Some("organization_policy_route_incompatible") => RouteReadiness::ConnectedButBlocked {
            reason: "organization policy blocks replacement on this route".into(),
            remediation: "ask the administrator to configure a compatible route".into(),
        },
        Some(reason) => RouteReadiness::ConnectedButBlocked {
            reason: format!("matching is unavailable ({reason})"),
            remediation: "run `wayexpand status` and `wayexpand doctor` for details".into(),
        },
    }
}

pub(crate) fn unit_failed(service: &str) -> bool {
    crate::setup_ibus::command_output("systemctl", &["--user", "is-failed", service])
        .is_some_and(|state| state.trim() == "failed")
}

/// Wait (bounded) until the daemon serves `expected_source` with an output
/// route. This is not an insertion test: setup's application test remains
/// the step that verifies text.
/// One look at a starting service, for [`wait_for_readiness`].
pub(crate) enum ReadinessPoll<T> {
    Ready(T),
    /// Not ready yet. `authorization_required` means a desktop permission
    /// prompt may be waiting for the person, so the longer allowance applies.
    Waiting {
        reason: String,
        authorization_required: bool,
    },
    /// Stop waiting: it will not become ready (the unit exited).
    GaveUp(String),
    /// Stop with this error.
    Failed(anyhow::Error),
}

/// Poll until ready, with the deadline every setup path shares: 20 seconds
/// for a service to start, extended to 120 seconds while a desktop
/// permission prompt may be open, then 20 more once the person answered.
/// Returns `Ok(Err(reason))` on timeout; cancellation is an error.
pub(crate) fn wait_for_readiness<T>(
    mut poll: impl FnMut() -> ReadinessPoll<T>,
) -> Result<std::result::Result<T, String>> {
    const READY_TIMEOUT: Duration = Duration::from_secs(20);
    // A desktop portal prompt waits for a person.
    const AUTHORIZATION_TIMEOUT: Duration = Duration::from_secs(120);
    const POLL: Duration = Duration::from_millis(250);
    let started = Instant::now();
    let mut deadline = started + READY_TIMEOUT;
    let mut announced_authorization = false;
    loop {
        crate::setup_transaction::check_cancelled()?;
        match poll() {
            ReadinessPoll::Ready(value) => return Ok(Ok(value)),
            ReadinessPoll::GaveUp(reason) => return Ok(Err(reason)),
            ReadinessPoll::Failed(error) => return Err(error),
            ReadinessPoll::Waiting {
                reason,
                authorization_required,
            } => {
                if authorization_required {
                    deadline = started + AUTHORIZATION_TIMEOUT;
                    if !announced_authorization {
                        println!("WAYEXPAND_SETUP_PROGRESS=desktop_permission_required");
                        println!("WayExpand is waiting for the desktop-controlled typing connection. Approve a permission prompt if one appears.");
                        announced_authorization = true;
                    }
                } else if announced_authorization {
                    // The attempt left the pending-authorization state
                    // without becoming ready. Do not keep the longer
                    // portal allowance after it entered ordinary failure
                    // or backoff, and tell the GUI the person is no
                    // longer being waited for. Service startup gets its
                    // own allowance after the person answered, within an
                    // overall bound.
                    deadline = (Instant::now() + READY_TIMEOUT)
                        .min(started + AUTHORIZATION_TIMEOUT + READY_TIMEOUT);
                    println!("WAYEXPAND_SETUP_PROGRESS=service_starting");
                    announced_authorization = false;
                }
                if Instant::now() >= deadline {
                    return Ok(Err(reason));
                }
            }
        }
        std::thread::sleep(POLL);
    }
}

/// Whether the daemon may be waiting on a desktop permission prompt: its
/// capture asks for authorization, or libei output is still connecting
/// through the RemoteDesktop portal (whose request is bounded at 30 s).
pub(crate) fn status_awaits_authorization(status: &DaemonStatus) -> bool {
    matches!(
        status.field("state"),
        Some("authorization_required" | "waiting_for_authorization")
    ) || (status.bool_field("route_available") != Some(true)
        && status.field("backend") == Some("libei")
        && status.field("output_connection_state") == Some("reconnecting"))
}

pub(crate) fn wait_for_route_ready(service: &str, expected: &ExpectedSetupRoute) -> Result<()> {
    let outcome = wait_for_readiness(|| {
        if unit_failed(service) {
            return ReadinessPoll::GaveUp("the service exited".to_owned());
        }
        let Ok(response) = crate::doctor::status::read_daemon_status() else {
            return ReadinessPoll::Waiting {
                reason: "the daemon did not answer on its control socket".to_owned(),
                authorization_required: false,
            };
        };
        let status = DaemonStatus::parse(&response);
        match assess_route_status(&status, expected) {
            RouteReadiness::Ready { matching_note } => {
                println!(
                    "The service is running on the expected {} route, backend {}, and configuration {}.",
                    expected.route_id,
                    expected.backend,
                    expected.config_path.display()
                );
                if let Some(note) = matching_note {
                    println!(
                        "Matching is not active yet ({note}); `wayexpand status` explains it."
                    );
                }
                ReadinessPoll::Ready(())
            }
            RouteReadiness::AwaitingCompatibleApplication { reason } => {
                println!("The service is connected, but matching is waiting for a compatible application: {reason}.");
                println!("Continue setup and run the first expansion test in an application allowed by your snippet's application scope.");
                ReadinessPoll::Ready(())
            }
            RouteReadiness::ConnectedButBlocked {
                reason,
                remediation,
            } => {
                println!("SETUP RESULT: ACTION REQUIRED");
                ReadinessPoll::Failed(anyhow::anyhow!(
                    "WX-SETUP-SERVICE-002: {service} is connected, but cannot expand: {reason}; {remediation}"
                ))
            }
            RouteReadiness::Waiting {
                reason,
                authorization_required,
            } => ReadinessPoll::Waiting {
                reason,
                authorization_required,
            },
        }
    })?;
    if let Err(last_reason) = outcome {
        println!("SETUP RESULT: ACTION REQUIRED");
        bail!(
            "WX-SETUP-SERVICE-001: {service} started, but the daemon is not ready: {last_reason}. Check `journalctl --user -u {service}` and `wayexpand doctor`."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setup_wait_recognizes_a_pending_desktop_permission() {
        let status = |fields: &str| DaemonStatus::parse(fields);
        assert!(status_awaits_authorization(&status(
            "state=authorization_required\n"
        )));
        assert!(status_awaits_authorization(&status(
            "state=running\nbackend=libei\noutput_connection_state=reconnecting\n"
        )));
        // A companion whose libei output is already up is not waiting on
        // a person.
        assert!(!status_awaits_authorization(&status(
            "state=running\nbackend=libei\nroute_available=true\noutput_connection_state=connected\n"
        )));
        assert!(!status_awaits_authorization(&status(
            "state=connected\nbackend=libei\noutput_connection_state=failed\n"
        )));
    }

    #[test]
    fn the_shared_readiness_wait_returns_what_the_poll_decides() {
        // The wait checks the process-wide cancellation state, which a
        // setup_transaction test sets to "cancelled" for a moment.
        let _guard = crate::setup_transaction::TRANSACTION_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut polls = 0;
        let ready = wait_for_readiness(|| {
            polls += 1;
            if polls < 3 {
                ReadinessPoll::Waiting {
                    reason: "starting".into(),
                    authorization_required: polls == 1,
                }
            } else {
                ReadinessPoll::Ready(polls)
            }
        })
        .unwrap();
        assert_eq!(ready, Ok(3));
        assert_eq!(
            wait_for_readiness::<()>(|| ReadinessPoll::GaveUp("the service exited".into()))
                .unwrap(),
            Err("the service exited".to_owned())
        );
        assert!(
            wait_for_readiness::<()>(|| ReadinessPoll::Failed(anyhow::anyhow!("blocked"))).is_err()
        );
    }

    fn parse_manager_environment(output: &str) -> BTreeMap<String, String> {
        output
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    fn session<'a>(values: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            values
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn show_environment_quoting_is_decoded_exactly() {
        let output = concat!(
            "PLAIN=/run/user/1000/wayland-0\n",
            "SPACED=\"/home/u/My Config/a\\\"b\\\\c\\$d\"\n",
            "CONTROL=$'tab\\there\\nnew\\x41\\101\\303\\274\\u00e9\\'q\\\\'\n",
        );
        let manager = parse_show_environment(output).unwrap();
        assert_eq!(manager["PLAIN"], "/run/user/1000/wayland-0");
        assert_eq!(manager["SPACED"], "/home/u/My Config/a\"b\\c$d");
        assert_eq!(manager["CONTROL"], "tab\there\nnewAAüé'q\\");
        // Forms that cannot be decoded with certainty are refused.
        assert_eq!(parse_show_environment("X=$'\\z'\n"), None);
        assert_eq!(parse_show_environment("X=$'unterminated\n"), None);
        assert_eq!(parse_show_environment("X=a'b\n"), None);
        assert_eq!(parse_show_environment("X=$'\\377'\n"), None);
    }

    #[test]
    fn the_manager_environment_is_read_with_exact_values() {
        // busctl's JSON form, for values `show-environment` would escape.
        let output = r#"{"type":"as","data":["WAYLAND_DISPLAY=wayland-0","WAYEXPAND_CONFIG=/home/u/My \"Config\"/a\\b/ünï\tx.toml","EMPTY="]}"#;
        let manager = parse_manager_environment_json(output).unwrap();
        assert_eq!(manager["WAYLAND_DISPLAY"], "wayland-0");
        assert_eq!(
            manager["WAYEXPAND_CONFIG"],
            "/home/u/My \"Config\"/a\\b/ünï\tx.toml"
        );
        assert_eq!(manager["EMPTY"], "");
        assert_eq!(parse_manager_environment_json("WAYLAND_DISPLAY=x"), None);
        assert_eq!(
            parse_manager_environment_json(r#"{"type":"s","data":"x"}"#),
            None
        );
    }

    fn units(states: &[(&'static str, &str, &str)]) -> Vec<(&'static str, String, String)> {
        states
            .iter()
            .map(|(unit, file, active)| (*unit, (*file).to_owned(), (*active).to_owned()))
            .collect()
    }

    #[test]
    fn the_login_integration_recovers_only_the_selected_failed_route() {
        use crate::route_topology::Topology;
        let failed = units(&[
            ("wayexpand-input-method.service", "enabled", "failed"),
            ("wayexpand-evdev.service", "disabled", "failed"),
            ("wayexpand-control.service", "disabled", "inactive"),
        ]);
        // Recovered even when no variable changed.
        assert_eq!(
            login_route_action(&failed, false, false, false),
            LoginRouteAction::Recover(Topology::InputMethod)
        );
        let running = units(&[("wayexpand-evdev.service", "enabled", "active")]);
        assert_eq!(
            login_route_action(&running, false, false, true),
            LoginRouteAction::Restart(Topology::GlobalEvdev)
        );
        assert_eq!(
            login_route_action(&running, true, false, true),
            LoginRouteAction::Restart(Topology::ScopedEvdev)
        );
        assert_eq!(
            login_route_action(&running, false, false, false),
            LoginRouteAction::Leave(Topology::GlobalEvdev, "active".into())
        );
        // An enabled route is selected for this login even if the compositor
        // did not activate graphical-session.target for it.
        let stopped = units(&[("wayexpand-evdev.service", "enabled", "inactive")]);
        assert_eq!(
            login_route_action(&stopped, false, false, false),
            LoginRouteAction::Start(Topology::GlobalEvdev)
        );
        let none = units(&[("wayexpand-evdev.service", "disabled", "failed")]);
        assert_eq!(
            login_route_action(&none, false, false, true),
            LoginRouteAction::NoneSelected
        );
        let two = units(&[
            ("wayexpand-control.service", "enabled", "failed"),
            ("wayexpand-evdev.service", "enabled-runtime", "failed"),
        ]);
        assert_eq!(
            login_route_action(&two, true, false, true),
            LoginRouteAction::Ambiguous
        );
    }

    #[test]
    fn the_login_integration_recovers_the_ibus_control_companion() {
        use crate::route_topology::Topology;
        // GNOME/KDE IBus setup leaves only the control companion enabled.
        let ibus = units(&[
            ("wayexpand-input-method.service", "disabled", "inactive"),
            ("wayexpand-evdev.service", "disabled", "inactive"),
            ("wayexpand-control.service", "enabled", "failed"),
        ]);
        assert_eq!(
            login_route_action(&ibus, false, false, false),
            LoginRouteAction::Recover(Topology::IbusWithControl)
        );
        assert_eq!(
            login_route_action(&[], false, true, false),
            LoginRouteAction::Leave(Topology::IbusOnly, "desktop-managed".into())
        );
        assert_eq!(
            login_route_action(&[], false, false, false),
            LoginRouteAction::NoneSelected
        );
    }

    #[test]
    fn standalone_compositors_are_not_assumed_to_run_xdg_autostart() {
        assert_eq!(
            autostart_support(Some("sway"), false),
            AutostartSupport::NotDetected
        );
        assert_eq!(
            autostart_support(Some("Hyprland"), false),
            AutostartSupport::NotDetected
        );
        assert_eq!(
            autostart_support(None, false),
            AutostartSupport::NotDetected
        );
        assert!(matches!(
            autostart_support(Some("sway"), true),
            AutostartSupport::Processed(_)
        ));
        assert!(matches!(
            autostart_support(Some("ubuntu:GNOME"), false),
            AutostartSupport::Processed(_)
        ));
        assert!(matches!(
            autostart_support(Some("KDE"), false),
            AutostartSupport::Processed(_)
        ));
        let sway = compositor_startup_line(
            wayexpand_backend_selection::Compositor::Sway,
            "/usr/bin/wayexpand",
        )
        .unwrap();
        assert!(sway.ends_with("exec /usr/bin/wayexpand setup --sync-session"));
    }

    #[test]
    fn persistence_is_verified_only_by_a_ready_service_after_installation() {
        use LoginOutcome::*;
        let status = |installed, last_run, installed_at| LoginIntegrationStatus {
            installed,
            last_run,
            installed_at,
        };
        assert!(status(true, Some((200, ServiceReady)), Some(100)).verified());
        assert!(status(true, Some((200, IbusEngineReady)), Some(100)).verified());
        assert!(!status(true, Some((50, ServiceReady)), Some(100)).verified());
        // Runs that executed but did not find a ready service prove nothing.
        for outcome in [
            ServiceNotReady,
            NoGraphicalSession,
            NoRouteEnabled,
            Failed,
            LegacySucceeded,
        ] {
            assert!(
                !status(true, Some((200, outcome)), Some(100)).verified(),
                "{outcome:?}"
            );
        }
        assert!(!status(true, None, Some(100)).verified());
        assert!(!status(false, Some((200, ServiceReady)), Some(100)).verified());
        assert_eq!(
            parse_login_sync_record("1700 service_ready\n"),
            Some((1700, ServiceReady))
        );
        assert_eq!(
            parse_login_sync_record("1700 succeeded"),
            Some((1700, LegacySucceeded))
        );
        assert_eq!(parse_login_sync_record("1700 failed"), Some((1700, Failed)));
        assert_eq!(parse_login_sync_record("1700 maybe"), None);
        for outcome in [
            ServiceReady,
            IbusEngineReady,
            ServiceNotReady,
            NoGraphicalSession,
            NoRouteEnabled,
            Failed,
        ] {
            assert_eq!(
                LoginOutcome::from_record_word(outcome.record_word()),
                Some(outcome)
            );
        }
    }

    #[test]
    fn graphical_session_count_ignores_other_users_and_ttys() {
        let list = "1 1000 stephan seat0 tty2\n2 1000 stephan seat1 tty3\n3 1001 other seat0 tty1\n4 1000 stephan - pts/0\n";
        assert_eq!(
            graphical_session_count(list, "stephan", |id| match id {
                "1" | "2" => Some("wayland".to_owned()),
                "3" => Some("x11".to_owned()),
                _ => Some("tty".to_owned()),
            }),
            2
        );
    }

    #[test]
    fn missing_and_stale_session_variables_are_imported() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-1\nHOME=/home/u\n");
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("XDG_CURRENT_DESKTOP", "sway"),
                ("SWAYSOCK", "/run/user/1000/sway-ipc.sock"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(
            changes.import,
            ["WAYLAND_DISPLAY", "XDG_CURRENT_DESKTOP", "SWAYSOCK"]
        );
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn another_sessions_compositor_socket_is_removed() {
        let manager = parse_manager_environment(
            "WAYLAND_DISPLAY=wayland-0\nXDG_CURRENT_DESKTOP=KDE\nSWAYSOCK=/run/user/1000/old.sock\n",
        );
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("XDG_CURRENT_DESKTOP", "KDE"),
            ]),
            &manager,
        )
        .unwrap();
        assert!(changes.import.is_empty());
        assert_eq!(changes.unset, ["SWAYSOCK"]);
    }

    #[test]
    fn another_sessions_desktop_identity_is_removed() {
        let manager = parse_manager_environment(
            "WAYLAND_DISPLAY=wayland-0\nXDG_CURRENT_DESKTOP=GNOME\nXDG_SESSION_TYPE=wayland\n",
        );
        let changes =
            environment_changes(session(&[("WAYLAND_DISPLAY", "wayland-0")]), &manager).unwrap();
        assert_eq!(changes.unset, ["XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE"]);
    }

    #[test]
    fn empty_session_values_clear_stale_manager_values() {
        let manager = parse_manager_environment(
            "WAYLAND_DISPLAY=wayland-0\nSWAYSOCK=/run/user/1000/old.sock\n",
        );
        let changes = environment_changes(
            session(&[("WAYLAND_DISPLAY", "wayland-0"), ("SWAYSOCK", "")]),
            &manager,
        )
        .unwrap();
        assert_eq!(changes.unset, ["SWAYSOCK"]);
    }

    #[test]
    fn x11_session_imports_display_credentials_and_removes_stale_wayland_state() {
        let manager = parse_manager_environment(
            "WAYLAND_DISPLAY=wayland-0\nDISPLAY=:7\nXAUTHORITY=/tmp/old-cookie\nSWAYSOCK=/run/user/1000/old.sock\nXDG_CURRENT_DESKTOP=GNOME\nXDG_SESSION_TYPE=wayland\n",
        );
        let changes = environment_changes(
            session(&[
                ("DISPLAY", ":1"),
                ("XAUTHORITY", "/run/user/1000/xauth"),
                ("XDG_CURRENT_DESKTOP", "KDE"),
                ("XDG_SESSION_TYPE", "x11"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(
            changes.import,
            [
                "DISPLAY",
                "XAUTHORITY",
                "XDG_CURRENT_DESKTOP",
                "XDG_SESSION_TYPE"
            ]
        );
        assert_eq!(changes.unset, ["WAYLAND_DISPLAY", "SWAYSOCK"]);
    }

    #[test]
    fn nothing_changes_outside_a_graphical_session_or_when_in_step() {
        let manager = parse_manager_environment("SWAYSOCK=/run/user/1000/sway.sock\n");
        // An SSH or TTY shell describes no session: leave the manager alone.
        assert_eq!(environment_changes(session(&[]), &manager), None);
        assert_eq!(
            environment_changes(session(&[("WAYLAND_DISPLAY", "")]), &manager),
            None
        );
        let in_step = parse_manager_environment("WAYLAND_DISPLAY=wayland-0\n");
        assert_eq!(
            environment_changes(session(&[("WAYLAND_DISPLAY", "wayland-0")]), &in_step),
            Some(EnvironmentChanges::default())
        );
    }

    #[test]
    fn an_explicit_seat_is_imported_but_never_removed() {
        let manager =
            parse_manager_environment("WAYLAND_DISPLAY=wayland-0\nWAYEXPAND_SEAT=seat1\n");
        let changes =
            environment_changes(session(&[("WAYLAND_DISPLAY", "wayland-0")]), &manager).unwrap();
        assert_eq!(changes, EnvironmentChanges::default());
    }

    #[test]
    fn explicit_direct_libei_socket_is_imported_but_never_cleared() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-0\n");
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("LIBEI_SOCKET", "/run/user/1000/eis.sock"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(changes.import, ["LIBEI_SOCKET"]);
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn gui_selected_configuration_path_reaches_the_service_manager() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-0\n");
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("WAYEXPAND_CONFIG", "/home/user/work/snippets.toml"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(changes.import, ["WAYEXPAND_CONFIG"]);
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn explicit_xkb_fallback_reaches_the_evdev_service_manager() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-0\n");
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("WAYEXPAND_XKB_FALLBACK_LAYOUT", "de"),
                ("WAYEXPAND_XKB_FALLBACK_VARIANT", "nodeadkeys"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(
            changes.import,
            [
                "WAYEXPAND_XKB_FALLBACK_LAYOUT",
                "WAYEXPAND_XKB_FALLBACK_VARIANT"
            ]
        );
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn persisted_static_layout_is_restored_when_login_shell_omits_it() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-1\n");
        let preferences = BTreeMap::from([
            ("WAYEXPAND_XKB_FALLBACK_LAYOUT".to_owned(), "de".to_owned()),
            (
                "WAYEXPAND_XKB_FALLBACK_VARIANT".to_owned(),
                "nodeadkeys".to_owned(),
            ),
        ]);
        let changes = environment_changes(
            |name| {
                session_value_with_preferences(
                    name,
                    |key| (key == "WAYLAND_DISPLAY").then(|| "wayland-1".to_owned()),
                    &preferences,
                )
            },
            &manager,
        )
        .unwrap();
        assert_eq!(
            changes.import,
            [
                "WAYEXPAND_XKB_FALLBACK_LAYOUT",
                "WAYEXPAND_XKB_FALLBACK_VARIANT"
            ]
        );
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn current_session_setting_overrides_persisted_setting() {
        let preferences =
            BTreeMap::from([("WAYEXPAND_XKB_FALLBACK_LAYOUT".to_owned(), "de".to_owned())]);
        assert_eq!(
            session_value_with_preferences(
                "WAYEXPAND_XKB_FALLBACK_LAYOUT",
                |_| Some("us".to_owned()),
                &preferences,
            ),
            Some("us".to_owned())
        );
    }

    #[test]
    fn saving_session_integration_preserves_unexported_settings_and_accepts_explicit_clear() {
        let previous = BTreeMap::from([
            ("WAYEXPAND_XKB_FALLBACK_LAYOUT".to_owned(), "de".to_owned()),
            (
                "WAYEXPAND_XKB_FALLBACK_VARIANT".to_owned(),
                "nodeadkeys".to_owned(),
            ),
        ]);
        let unchanged = merge_session_settings(&previous, |_| None);
        assert_eq!(unchanged, previous);

        let cleared = merge_session_settings(&previous, |name| {
            (name == "WAYEXPAND_XKB_FALLBACK_LAYOUT").then_some(None)
        });
        assert!(!cleared.contains_key("WAYEXPAND_XKB_FALLBACK_LAYOUT"));
        assert!(!cleared.contains_key("WAYEXPAND_XKB_FALLBACK_VARIANT"));
    }

    #[test]
    fn clearing_experimental_preference_preserves_static_layout_settings() {
        let directory = env::temp_dir().join(format!(
            "wayexpand-clear-experimental-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join("wayexpand/session-settings.json");
        let values = BTreeMap::from([
            ("WAYEXPAND_XKB_FALLBACK_LAYOUT".to_owned(), "de".to_owned()),
            (
                "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH".to_owned(),
                "1".to_owned(),
            ),
        ]);
        write_persistent_session_settings_at(&path, &values).unwrap();

        assert!(clear_persistent_experimental_setting_at(&path).unwrap());
        assert_eq!(
            read_persistent_session_settings_at(&path).unwrap(),
            BTreeMap::from([("WAYEXPAND_XKB_FALLBACK_LAYOUT".to_owned(), "de".to_owned())])
        );
        assert!(!clear_persistent_experimental_setting_at(&path).unwrap());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn clearing_static_layout_removes_the_whole_map_but_preserves_experimental_consent() {
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-clear-layout-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join("wayexpand/session-settings.json");
        write_persistent_session_settings_at(
            &path,
            &BTreeMap::from([
                ("WAYEXPAND_XKB_FALLBACK_LAYOUT".to_owned(), "de".to_owned()),
                (
                    "WAYEXPAND_XKB_FALLBACK_VARIANT".to_owned(),
                    "nodeadkeys".to_owned(),
                ),
                (
                    "WAYEXPAND_XKB_FALLBACK_MODEL".to_owned(),
                    "pc105".to_owned(),
                ),
                (
                    "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH".to_owned(),
                    "1".to_owned(),
                ),
            ]),
        )
        .unwrap();

        assert!(clear_persistent_static_layout_at(&path).unwrap());
        assert_eq!(
            read_persistent_session_settings_at(&path).unwrap(),
            BTreeMap::from([(
                "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH".to_owned(),
                "1".to_owned(),
            )])
        );
        assert!(!clear_persistent_static_layout_at(&path).unwrap());
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn malformed_preferences_do_not_block_planning_and_can_be_quarantined_unparsed() {
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-bad-session-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join("config/wayexpand/session-settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let malformed = b"{ this is intentionally not JSON";
        fs::write(&path, malformed).unwrap();

        assert!(read_session_settings_for_planning_at(&path).is_empty());
        assert_eq!(fs::read(&path).unwrap(), malformed);

        let quarantined = quarantine_session_settings_at(&path).unwrap().unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(quarantined).unwrap(), malformed);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn preference_health_reports_recovery_without_exposing_saved_values() {
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-session-preference-health-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(SESSION_SETTINGS_FILE);

        fs::write(&path, b"not-json").unwrap();
        assert_eq!(
            persistent_session_settings_problem_at(&path),
            Some("saved session preferences cannot be read")
        );

        fs::write(
            &path,
            br#"{"WAYEXPAND_XKB_FALLBACK_LAYOUT":"de","WAYEXPAND_XKB_FALLBACK_VARIANT":"definitely-not-a-layout"}"#,
        )
        .unwrap();
        assert_eq!(
            persistent_session_settings_problem_at(&path),
            Some("saved fixed keyboard layout is invalid")
        );

        fs::write(&path, br#"{"WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH":"yes"}"#).unwrap();
        assert_eq!(
            persistent_session_settings_problem_at(&path),
            Some("saved experimental input-method setting is invalid")
        );

        fs::write(&path, br#"{"WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH":"1"}"#).unwrap();
        assert_eq!(persistent_session_settings_problem_at(&path), None);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn invalid_saved_layout_is_ignored_without_blocking_other_route_settings() {
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-invalid-layout-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join("session-settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{
  "WAYEXPAND_XKB_FALLBACK_LAYOUT": "not-a-real-layout",
  "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH": "1"
}"#,
        )
        .unwrap();

        let preferences = read_session_settings_for_planning_at(&path);
        assert_eq!(
            preferences,
            BTreeMap::from([(
                "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH".to_owned(),
                "1".to_owned()
            )])
        );
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-1\n");
        let changes = environment_changes_with_preferences(
            |name| (name == "WAYLAND_DISPLAY").then(|| "wayland-1".to_owned()),
            &manager,
            &preferences,
        )
        .unwrap()
        .unwrap();
        assert_eq!(changes.import, ["WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH"]);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn replacing_persisted_layout_does_not_retain_an_omitted_variant() {
        let previous = BTreeMap::from([
            ("WAYEXPAND_XKB_FALLBACK_LAYOUT".to_owned(), "de".to_owned()),
            (
                "WAYEXPAND_XKB_FALLBACK_VARIANT".to_owned(),
                "nodeadkeys".to_owned(),
            ),
            (
                "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH".to_owned(),
                "1".to_owned(),
            ),
        ]);
        let replaced = merge_session_settings(&previous, |name| {
            (name == "WAYEXPAND_XKB_FALLBACK_LAYOUT").then_some(Some("us".to_owned()))
        });
        assert_eq!(
            replaced.get("WAYEXPAND_XKB_FALLBACK_LAYOUT"),
            Some(&"us".to_owned())
        );
        assert!(!replaced.contains_key("WAYEXPAND_XKB_FALLBACK_VARIANT"));
        assert_eq!(
            replaced.get("WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH"),
            Some(&"1".to_owned())
        );
    }

    #[test]
    fn current_xkb_layout_replaces_the_saved_map_as_one_unit() {
        let preferences = BTreeMap::from([
            ("WAYEXPAND_XKB_FALLBACK_LAYOUT".to_owned(), "de".to_owned()),
            (
                "WAYEXPAND_XKB_FALLBACK_VARIANT".to_owned(),
                "nodeadkeys".to_owned(),
            ),
            (
                "WAYEXPAND_XKB_FALLBACK_MODEL".to_owned(),
                "pc105".to_owned(),
            ),
        ]);
        let manager = parse_manager_environment(concat!(
            "WAYLAND_DISPLAY=wayland-1\n",
            "WAYEXPAND_XKB_FALLBACK_LAYOUT=de\n",
            "WAYEXPAND_XKB_FALLBACK_VARIANT=nodeadkeys\n",
            "WAYEXPAND_XKB_FALLBACK_MODEL=pc105\n",
        ));
        let changes = environment_changes_with_preferences(
            |name| match name {
                "WAYLAND_DISPLAY" => Some("wayland-1".to_owned()),
                "WAYEXPAND_XKB_FALLBACK_LAYOUT" => Some("us".to_owned()),
                _ => None,
            },
            &manager,
            &preferences,
        )
        .unwrap()
        .unwrap();

        assert_eq!(changes.import, ["WAYEXPAND_XKB_FALLBACK_LAYOUT"]);
        assert_eq!(
            changes.unset,
            [
                "WAYEXPAND_XKB_FALLBACK_VARIANT",
                "WAYEXPAND_XKB_FALLBACK_MODEL"
            ]
        );
    }

    #[test]
    fn invalid_effective_xkb_map_is_rejected_before_manager_mutation() {
        let preferences = BTreeMap::from([
            ("WAYEXPAND_XKB_FALLBACK_LAYOUT".to_owned(), "de".to_owned()),
            (
                "WAYEXPAND_XKB_FALLBACK_VARIANT".to_owned(),
                "nodeadkeys".to_owned(),
            ),
        ]);
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-1\n");
        let result = environment_changes_with_preferences(
            |name| match name {
                "WAYLAND_DISPLAY" => Some("wayland-1".to_owned()),
                "WAYEXPAND_XKB_FALLBACK_LAYOUT" => Some("not-a-real-layout".to_owned()),
                _ => None,
            },
            &manager,
            &preferences,
        );
        assert!(result.is_err());
    }

    #[test]
    fn incomplete_persisted_xkb_fallback_is_rejected() {
        let values = BTreeMap::from([(
            "WAYEXPAND_XKB_FALLBACK_VARIANT".to_owned(),
            "nodeadkeys".to_owned(),
        )]);
        assert!(validate_persistent_session_settings(&values).is_err());
    }

    #[test]
    fn persistent_session_settings_round_trip_into_a_new_graphical_session() {
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-session-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join("config/session-settings.json");
        assert!(read_persistent_session_settings_at(&path)
            .unwrap()
            .is_empty());

        let current = BTreeMap::from([
            ("WAYEXPAND_XKB_FALLBACK_LAYOUT".to_owned(), "de".to_owned()),
            (
                "WAYEXPAND_XKB_FALLBACK_VARIANT".to_owned(),
                "nodeadkeys".to_owned(),
            ),
            (
                "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH".to_owned(),
                "1".to_owned(),
            ),
        ]);
        persist_session_settings_at(&path, |name| current.get(name).cloned()).unwrap();
        let persisted = current;
        let loaded = read_persistent_session_settings_at(&path).unwrap();
        assert_eq!(loaded, persisted);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // Simulate a later compositor login whose session environment omits
        // the saved choices and whose systemd manager has not imported them.
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-2\n");
        let changes = environment_changes_with_preferences(
            |key| (key == "WAYLAND_DISPLAY").then(|| "wayland-2".to_owned()),
            &manager,
            &loaded,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            changes.import,
            [
                "WAYEXPAND_XKB_FALLBACK_LAYOUT",
                "WAYEXPAND_XKB_FALLBACK_VARIANT",
                "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH"
            ]
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn experimental_virtual_keyboard_opt_in_reaches_the_service_manager() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-0\n");
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH", "1"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(changes.import, ["WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH"]);
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn omitted_static_layout_and_experimental_opt_in_clear_stale_values() {
        let manager = parse_manager_environment(concat!(
            "WAYLAND_DISPLAY=wayland-0\n",
            "WAYEXPAND_XKB_FALLBACK_LAYOUT=de\n",
            "WAYEXPAND_XKB_FALLBACK_VARIANT=nodeadkeys\n",
            "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH=1\n",
        ));
        let changes =
            environment_changes(session(&[("WAYLAND_DISPLAY", "wayland-0")]), &manager).unwrap();
        assert_eq!(
            changes.unset,
            [
                "WAYEXPAND_XKB_FALLBACK_LAYOUT",
                "WAYEXPAND_XKB_FALLBACK_VARIANT",
                "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH"
            ]
        );
    }

    #[test]
    fn manager_only_direct_libei_socket_requires_explicit_resolution() {
        let manager = parse_manager_environment("LIBEI_SOCKET=/run/user/1000/old-eis.sock\n");
        assert!(has_unconfirmed_direct_libei_socket(None, &manager));
        assert!(!has_unconfirmed_direct_libei_socket(
            Some("/run/user/1000/eis.sock"),
            &manager
        ));
    }

    #[test]
    fn autostart_executable_uses_desktop_entry_escaping() {
        assert_eq!(
            desktop_exec_quote("/home/alice/My App/wayexpand"),
            "\"/home/alice/My App/wayexpand\""
        );
        assert_eq!(
            desktop_exec_quote("/home/alice/100%/wayexpand"),
            "\"/home/alice/100%%/wayexpand\""
        );
    }

    #[test]
    fn session_login_entry_is_atomically_installed_and_removed() {
        let root = env::temp_dir().join(format!(
            "wayexpand-session-entry-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = root.join("autostart/wayexpand-session-environment.desktop");
        let settings_path = root.join("config/wayexpand/session-settings.json");
        let installed = write_session_autostart_at(
            &path,
            Path::new("/home/alice/My App/wayexpand"),
            &settings_path,
            |name| match name {
                "WAYEXPAND_XKB_FALLBACK_LAYOUT" => Some("de".into()),
                "WAYEXPAND_XKB_FALLBACK_VARIANT" => Some("nodeadkeys".into()),
                "WAYEXPAND_XKB_FALLBACK_MODEL" => Some("pc105".into()),
                _ => None,
            },
        )
        .unwrap();
        assert_eq!(installed, path);
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.contains(SESSION_AUTOSTART_MARKER));
        assert!(contents.contains("Exec=\"/home/alice/My App/wayexpand\" setup --sync-session"));
        let saved_settings = read_persistent_session_settings_at(&settings_path).unwrap();
        assert_eq!(saved_settings["WAYEXPAND_XKB_FALLBACK_LAYOUT"], "de");
        assert_eq!(
            saved_settings["WAYEXPAND_XKB_FALLBACK_VARIANT"],
            "nodeadkeys"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
        write_session_autostart_at(
            &path,
            Path::new("/home/alice/My App/wayexpand"),
            &settings_path,
            |name| match name {
                "WAYEXPAND_XKB_FALLBACK_LAYOUT" => Some("de".into()),
                "WAYEXPAND_XKB_FALLBACK_VARIANT" => Some("nodeadkeys".into()),
                "WAYEXPAND_XKB_FALLBACK_MODEL" => Some("pc105".into()),
                _ => None,
            },
        )
        .unwrap();
        assert!(remove_session_autostart_at(&path).unwrap());
        assert!(!path.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn session_login_entry_never_replaces_or_removes_an_unmanaged_file() {
        let root = env::temp_dir().join(format!(
            "wayexpand-session-entry-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = root.join("autostart/wayexpand-session-environment.desktop");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "[Desktop Entry]\nName=User entry\n").unwrap();
        assert!(write_session_autostart(&path, Path::new("/usr/bin/wayexpand")).is_err());
        assert!(remove_session_autostart_at(&path).is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[Desktop Entry]\nName=User entry\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    fn status(fields: &str) -> DaemonStatus {
        DaemonStatus::parse(&format!("status_schema={CONTROL_STATUS_SCHEMA}\n{fields}"))
    }

    fn expected_input_method() -> ExpectedSetupRoute {
        ExpectedSetupRoute {
            source: "input-method".into(),
            route_id: "input-method-v2".into(),
            backend: "input-method-v2".into(),
            config_path: "/home/user/.config/wayexpand/expansions.toml".into(),
            // A fixed identity: a build without git metadata (the clean
            // source build) has an unknown commit, which never matches.
            build_commit: "0123456789ab".into(),
            build_version: "1.3.7-dev+0123456789ab".into(),
        }
    }

    fn expected_evdev() -> ExpectedSetupRoute {
        ExpectedSetupRoute {
            source: "evdev".into(),
            route_id: "kde-evdev-libei".into(),
            backend: "libei".into(),
            ..expected_input_method()
        }
    }

    fn ready_status(expected: &ExpectedSetupRoute) -> String {
        format!(
            "daemon_commit={}\ndaemon_version={}\nsource={}\nroute_id={}\nbackend={}\nstate=connected\nbackend_policy_blocked=false\nconfig_state=ok\nconfig_generation=1\nconfig_loaded_at_unix=1\nconfig_active_path={}\nroute_available=true\nmatching_available=true\nmatching_unavailable_reason=none\n",
            expected.build_commit,
            expected.build_version,
            expected.source,
            expected.route_id,
            expected.backend,
            escape_status_value(&expected.config_path.to_string_lossy()),
        )
    }

    #[test]
    fn a_connected_route_with_output_is_ready() {
        let expected = expected_input_method();
        assert_eq!(
            assess_route_status(&status(&ready_status(&expected)), &expected),
            RouteReadiness::Ready {
                matching_note: None
            }
        );
        let paused = ready_status(&expected).replace("reason=none", "reason=paused");
        assert!(matches!(
            assess_route_status(&status(&paused), &expected),
            RouteReadiness::ConnectedButBlocked { .. }
        ));
    }

    #[test]
    fn final_setup_commit_requires_the_exact_active_route_and_config() {
        let expected = expected_input_method();
        let active = status(&ready_status(&expected));
        assert!(committed_route_matches(&active, &expected));

        // A scoped route remains the expected route while setup's own
        // window is outside its application allowlist.
        let scoped = status(
            &ready_status(&expected)
                .replace("matching_available=true", "matching_available=false")
                .replace(
                    "matching_unavailable_reason=none",
                    "matching_unavailable_reason=application_scope_denied",
                ),
        );
        assert!(committed_route_matches(&scoped, &expected));

        for changed in [
            ready_status(&expected).replace("route_id=input-method-v2", "route_id=other"),
            ready_status(&expected).replace("backend=input-method-v2", "backend=other"),
            ready_status(&expected).replace("config_active_path=", "config_active_path=/other/"),
            ready_status(&expected).replace("daemon_version=", "daemon_version=old-"),
            ready_status(&expected).replace("route_available=true", "route_available=false"),
        ] {
            assert!(
                !committed_route_matches(&status(&changed), &expected),
                "unexpectedly accepted changed route status: {changed}"
            );
        }
    }

    #[test]
    fn archive_build_identity_is_checked_by_the_setup_readiness_path() {
        let mut expected = expected_input_method();
        expected.build_commit = "unknown".into();
        expected.build_version = "1.3.7-src+0123456789abcdef0123456789abcdef".into();
        let ready = status(&ready_status(&expected));
        assert_eq!(
            assess_route_status(&ready, &expected),
            RouteReadiness::Ready {
                matching_note: None
            }
        );

        let stale = status(&ready_status(&expected).replace(
            &expected.build_version,
            "1.3.7-src+fedcba9876543210fedcba9876543210",
        ));
        assert!(matches!(
            assess_route_status(&stale, &expected),
            RouteReadiness::Waiting { reason, .. }
                if reason == "the running daemon is not this WayExpand build"
        ));
    }

    #[test]
    fn application_scopes_wait_for_a_compatible_test_application() {
        let expected = expected_input_method();
        for reason in ["application_scope_unknown", "application_scope_denied"] {
            let fields =
                ready_status(&expected).replace("reason=none", &format!("reason={reason}"));
            assert!(matches!(
                assess_route_status(&status(&fields), &expected),
                RouteReadiness::AwaitingCompatibleApplication { .. }
            ));
        }
    }

    #[test]
    fn replacement_admission_blockers_are_not_ready() {
        let expected = expected_input_method();
        for reason in [
            "replacement_not_admitted",
            "organization_policy_route_incompatible",
        ] {
            let fields =
                ready_status(&expected).replace("reason=none", &format!("reason={reason}"));
            assert!(matches!(
                assess_route_status(&status(&fields), &expected),
                RouteReadiness::ConnectedButBlocked { .. }
            ));
        }
    }

    #[test]
    fn missing_matching_readiness_is_not_reported_as_ready() {
        let expected = expected_input_method();
        let incomplete = ready_status(&expected).replace("matching_unavailable_reason=none\n", "");
        assert!(matches!(
            assess_route_status(&status(&incomplete), &expected),
            RouteReadiness::ConnectedButBlocked { .. }
        ));
    }

    #[test]
    fn started_is_not_ready() {
        let expected = expected_input_method();
        let ready = ready_status(&expected);
        let waiting = |fields: &str, expected: &ExpectedSetupRoute| {
            matches!(
                assess_route_status(&status(fields), expected),
                RouteReadiness::Waiting { .. }
            )
        };
        // Another build (the old daemon before the restart took effect).
        assert!(waiting(
            &ready.replace(
                &format!("daemon_commit={}\n", expected.build_commit),
                "daemon_commit=old\n"
            ),
            &expected
        ));
        // Another route than the one just started.
        assert!(waiting(
            &ready,
            &ExpectedSetupRoute {
                source: "evdev".into(),
                ..expected.clone()
            }
        ));
        assert!(waiting(
            &ready,
            &ExpectedSetupRoute {
                route_id: "other-route".into(),
                ..expected.clone()
            }
        ));
        assert!(waiting(
            &ready,
            &ExpectedSetupRoute {
                backend: "other-backend".into(),
                ..expected.clone()
            }
        ));
        assert!(waiting(
            &ready,
            &ExpectedSetupRoute {
                config_path: "/other/config.toml".into(),
                ..expected.clone()
            }
        ));
        // Another input method holds the compositor interface, or the
        // socket is unreachable: the daemon reports itself reconnecting.
        assert!(waiting(
            &ready.replace("state=connected", "state=reconnecting"),
            &expected
        ));
        // Mandatory pass-through or output is unavailable.
        assert!(waiting(
            &ready.replace("route_available=true", "route_available=false"),
            &expected
        ));
        assert!(waiting(
            &ready.replace(
                "backend_policy_blocked=false",
                "backend_policy_blocked=true"
            ),
            &expected
        ));
        assert!(waiting(
            &ready.replace("config_state=ok", "config_state=invalid"),
            &expected
        ));
        let portal = ready.replace("state=connected", "state=waiting_for_authorization");
        assert_eq!(
            assess_route_status(&status(&portal), &expected),
            RouteReadiness::Waiting {
                reason: AUTHORIZATION_REASON.into(),
                authorization_required: true,
            }
        );
    }

    #[test]
    fn libei_portal_connection_progress_is_reported_as_permission_wait() {
        let expected = expected_evdev();
        let pending = ready_status(&expected)
            .replace("route_available=true", "route_available=false")
            + "output_connection_state=reconnecting\n";
        assert_eq!(
            assess_route_status(&status(&pending), &expected),
            RouteReadiness::Waiting {
                reason: AUTHORIZATION_REASON.into(),
                authorization_required: true,
            }
        );

        let backoff = pending.replace(
            "output_connection_state=reconnecting",
            "output_connection_state=backoff",
        );
        assert!(matches!(
            assess_route_status(&status(&backoff), &expected),
            RouteReadiness::Waiting { reason, .. }
                if reason == "no output route for replacements is available"
        ));
    }
}
