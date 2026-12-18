//! Turn on the two Wayfire settings WayExpand needs, with the user's consent.
//!
//! Wayfire ships input-method-v2 off (`WX-WAYFIRE-IM-001`) and keeps the
//! window under a launcher activated (`WX-WAYFIRE-FOCUS-001`). Both are one
//! line each under `[workarounds]` in `wayfire.ini`. Setup offers to add
//! them, keeps a backup, and replaces the file atomically with its mode
//! unchanged. Everything else in the file is left byte for byte.

use crate::*;
use std::os::unix::fs::PermissionsExt;

/// What WayExpand needs under `[workarounds]`.
const SETTINGS: [(&str, &str); 2] = [
    // Read only when Wayfire starts.
    ("enable_input_method_v2", "true"),
    // Applied while Wayfire runs.
    ("keep_last_toplevel_activated", "false"),
];
const SECTION: &str = "workarounds";

/// The `wayfire.ini` Wayfire loaded. Wayfire exports its path to its
/// clients; the default location is used only if that file exists.
pub(crate) fn config_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("WAYFIRE_CONFIG_FILE").filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    let path = config_home.join("wayfire.ini");
    path.is_file().then_some(path)
}

/// Section name of an INI header line, if it is one.
fn section_name(line: &str) -> Option<&str> {
    line.trim()
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .map(str::trim)
}

/// The key of a `key = value` line, ignoring comments.
fn key_of(line: &str) -> Option<&str> {
    let line = line.trim_start();
    if line.starts_with('#') || line.starts_with(';') {
        return None;
    }
    line.split_once('=').map(|(key, _)| key.trim())
}

/// `config` with every setting in [`SETTINGS`] in force, and the keys that
/// changed. `None` if nothing needs to change.
pub(crate) fn repaired(config: &str) -> Option<(String, Vec<&'static str>)> {
    let mut lines: Vec<String> = config.lines().map(str::to_owned).collect();
    let mut changed = Vec::new();
    for (key, value) in SETTINGS {
        let wanted = format!("{key} = {value}");
        let mut section = "";
        let mut found = false;
        let mut first_header = None;
        for (index, line) in lines.iter_mut().enumerate() {
            if let Some(name) = section_name(line) {
                section = if name == SECTION { SECTION } else { "" };
                if section == SECTION && first_header.is_none() {
                    first_header = Some(index);
                }
                continue;
            }
            if section != SECTION || key_of(line) != Some(key) {
                continue;
            }
            found = true;
            let current = line.split_once('=').map(|(_, value)| value.trim());
            if !current.is_some_and(|current| current.eq_ignore_ascii_case(value)) {
                *line = wanted.clone();
                if !changed.contains(&key) {
                    changed.push(key);
                }
            }
        }
        if found {
            continue;
        }
        changed.push(key);
        match first_header {
            Some(header) => {
                // At the end of the section, before any blank lines.
                let mut end = lines[header + 1..]
                    .iter()
                    .position(|line| section_name(line).is_some())
                    .map_or(lines.len(), |offset| header + 1 + offset);
                while end > header + 1 && lines[end - 1].trim().is_empty() {
                    end -= 1;
                }
                lines.insert(end, wanted);
            }
            None => {
                if lines.last().is_some_and(|line| !line.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.push(format!("[{SECTION}]"));
                lines.push(wanted);
            }
        }
    }
    if changed.is_empty() {
        return None;
    }
    let mut text = lines.join("\n");
    text.push('\n');
    Some((text, changed))
}

/// The result of [`apply`].
#[derive(Debug)]
pub(crate) struct Applied {
    pub(crate) backup: PathBuf,
    pub(crate) changed: Vec<&'static str>,
}

/// Back up `path` and write the repaired configuration over it. Refuses a
/// symlink (a dotfile manager's file is the user's to edit) or anything but
/// a regular file. `Ok(None)` when nothing needed to change.
pub(crate) fn apply(path: &Path) -> Result<Option<Applied>> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if metadata.file_type().is_symlink() {
        bail!(
            "{} is a symbolic link; edit the file it points to yourself",
            path.display()
        );
    }
    if !metadata.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    let config = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let Some((text, changed)) = repaired(&config) else {
        return Ok(None);
    };
    let backup = crate::backup::default_backup_destination(path);
    crate::backup::create_backup(path, &backup)?;
    write_replacing(path, &text, metadata.permissions().mode() & 0o7777)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(Some(Applied { backup, changed }))
}

/// Replace `path` by a rename from a new sibling file, so Wayfire, which
/// watches its configuration, never reads half a file.
fn write_replacing(path: &Path, text: &str, mode: u32) -> io::Result<()> {
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::other("the configuration path has no file name"))?;
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(file_name);
    temporary_name.push(format!(".{:016x}.tmp", u64::from_ne_bytes(random)));
    let temporary = path.with_file_name(temporary_name);
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// On Wayfire, offer to turn on what WayExpand needs. Only an interactive
/// setup edits the file, after asking; otherwise the lines are printed.
/// Returns `true` when setup must stop for a Wayfire restart.
pub(crate) fn offer_repair(
    capabilities: &wayexpand_backend_selection::Capabilities,
    interactive: bool,
) -> Result<bool> {
    if capabilities.compositor != wayexpand_backend_selection::Compositor::Wayfire {
        return Ok(false);
    }
    let Some(path) = config_path() else {
        if !capabilities.has_input_method_v2 {
            println!(
                "Wayfire has input-method-v2 turned off. Add these lines to wayfire.ini and restart Wayfire:\n\n  [workarounds]\n  enable_input_method_v2 = true\n  keep_last_toplevel_activated = false\n"
            );
        }
        return Ok(false);
    };
    let config = fs::read_to_string(&path).unwrap_or_default();
    let Some((_, changed)) = repaired(&config) else {
        if !capabilities.has_input_method_v2 {
            println!(
                "{} turns input-method-v2 on, but Wayfire reads it only when it starts. Restart Wayfire, then run `wayexpand setup` again.\n",
                path.display()
            );
        }
        return Ok(false);
    };
    println!(
        "Wayfire needs these settings under [workarounds] in {}:",
        path.display()
    );
    for key in &changed {
        let (_, value) = SETTINGS
            .iter()
            .find(|(name, _)| name == key)
            .expect("changed keys come from SETTINGS");
        let why = if *key == "enable_input_method_v2" {
            "lets WayExpand read and replace what you type (needs a Wayfire restart)"
        } else {
            "lets WayExpand see when a launcher or panel has the keyboard (applies at once)"
        };
        println!("  {key} = {value}    # {why}");
    }
    if !interactive {
        println!("Run `wayexpand setup` in a terminal to add them, or add them yourself.\n");
        return Ok(false);
    }
    if !crate::prompt_yes_no(
        "Add them now? The current file is backed up first. [Y/n] ",
        true,
    )? {
        println!("wayfire.ini was not changed.\n");
        return Ok(false);
    }
    let Some(applied) = apply(&path)? else {
        return Ok(false);
    };
    println!(
        "Updated {} (backup: {}).",
        path.display(),
        applied.backup.display()
    );
    if applied.changed.contains(&"enable_input_method_v2") && !capabilities.has_input_method_v2 {
        println!(
            "Restart Wayfire (log out and back in), then run `wayexpand setup` again to finish."
        );
        return Ok(true);
    }
    println!();
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enables_input_method(config: &str) -> bool {
        repaired(config).is_none_or(|(_, changed)| !changed.contains(&"enable_input_method_v2"))
    }

    #[test]
    fn a_missing_section_is_appended() {
        let (text, changed) = repaired("[core]\nplugins = foo\n").unwrap();
        assert_eq!(
            text,
            "[core]\nplugins = foo\n\n[workarounds]\nenable_input_method_v2 = true\n\
             keep_last_toplevel_activated = false\n"
        );
        assert_eq!(
            changed,
            ["enable_input_method_v2", "keep_last_toplevel_activated"]
        );
        assert!(repaired(&text).is_none(), "applying twice changes nothing");
    }

    #[test]
    fn existing_keys_are_changed_in_place_and_the_rest_kept() {
        let config = "# my config\n[workarounds]\n# keep_last_toplevel_activated = true\n\
                      keep_last_toplevel_activated = true\nother = 1\n[input]\nxkb_layout = de\n";
        let (text, changed) = repaired(config).unwrap();
        assert_eq!(
            text,
            "# my config\n[workarounds]\n# keep_last_toplevel_activated = true\n\
             keep_last_toplevel_activated = false\nother = 1\nenable_input_method_v2 = true\n\
             [input]\nxkb_layout = de\n"
        );
        assert_eq!(
            changed,
            ["enable_input_method_v2", "keep_last_toplevel_activated"]
        );
    }

    #[test]
    fn keys_of_other_sections_are_not_touched() {
        let config = "[other]\nenable_input_method_v2 = false\n[workarounds]\n\
                      enable_input_method_v2 = TRUE\nkeep_last_toplevel_activated = false\n";
        assert!(repaired(config).is_none());
        assert!(enables_input_method(config));
        assert!(!enables_input_method("[workarounds]\n"));
    }

    #[test]
    fn apply_keeps_a_backup_and_the_files_mode() {
        let directory =
            std::env::temp_dir().join(format!("wx-wayfire-{}-{}", std::process::id(), line!()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("wayfire.ini");
        let original = "[core]\nplugins = foo\n";
        fs::write(&path, original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();

        let applied = apply(&path).unwrap().expect("a change");
        assert_eq!(fs::read_to_string(&applied.backup).unwrap(), original);
        assert!(enables_input_method(&fs::read_to_string(&path).unwrap()));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
            0o640
        );
        assert!(apply(&path).unwrap().is_none(), "nothing left to change");

        let link = directory.join("linked.ini");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(apply(&link).is_err(), "a symlink is the user's to edit");
        fs::remove_dir_all(&directory).unwrap();
    }
}
