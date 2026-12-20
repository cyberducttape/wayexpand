//! Quick Picker shortcuts for compositors configured by text files: Sway,
//! Hyprland and niri.
//!
//! The binding lives in a file WayExpand owns beside the compositor's main
//! configuration (`wayexpand-shortcut.conf`, or `.kdl` for niri). The main
//! configuration gains one include line, marked with a comment, the first
//! time; nothing else in it is touched, and `remove` deletes only that line
//! and the owned file.
//!
//! - A key combination already bound in the main configuration or in a file
//!   it includes directly is refused, never overridden.
//! - The main configuration is never created: a compositor without one uses
//!   its system default, which a new file would replace.
//! - Every write is atomic (a temporary file renamed into place, keeping the
//!   original's permissions). A symlinked main configuration is edited at
//!   its target. The original is kept as `<config>.wayexpand-backup`.
//! - Sway and niri check the edited configuration with their own validators
//!   (`sway --validate`, `niri validate`); a failed check restores the
//!   previous files. Hyprland has no validator here, so its edit relies on
//!   the fixed syntax written and the conflict check.
//! - niri needs `include` support (niri 25.11 or newer); older versions fail
//!   the validation and nothing is kept.

use super::{Keys, PICKER_COMMAND};
use crate::*;
use std::collections::HashMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Marks the include line WayExpand adds, so `remove` finds only its own.
const MARKER: &str = "Added by `wayexpand shortcut`";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Compositor {
    Sway,
    Hyprland,
    Niri,
}

impl Compositor {
    pub(super) fn name(self) -> &'static str {
        match self {
            Compositor::Sway => "Sway",
            Compositor::Hyprland => "Hyprland",
            Compositor::Niri => "niri",
        }
    }

    fn main_config(self, config_home: &Path) -> PathBuf {
        match self {
            Compositor::Sway => config_home.join("sway/config"),
            Compositor::Hyprland => config_home.join("hypr/hyprland.conf"),
            Compositor::Niri => config_home.join("niri/config.kdl"),
        }
    }

    fn managed_file(self, config_home: &Path) -> PathBuf {
        match self {
            Compositor::Sway => config_home.join("sway/wayexpand-shortcut.conf"),
            Compositor::Hyprland => config_home.join("hypr/wayexpand-shortcut.conf"),
            Compositor::Niri => config_home.join("niri/wayexpand-shortcut.kdl"),
        }
    }

    fn comment(self) -> &'static str {
        match self {
            Compositor::Niri => "//",
            Compositor::Sway | Compositor::Hyprland => "#",
        }
    }

    /// The include line for `managed`, an absolute path, with the marker.
    fn include_line(self, managed: &Path) -> String {
        let path = managed.display();
        let directive = match self {
            Compositor::Sway => format!("include {path}"),
            Compositor::Hyprland => format!("source = {path}"),
            Compositor::Niri => format!("include \"{path}\""),
        };
        format!("{directive} {} {MARKER}", self.comment())
    }

    fn binding(self, keys: &Keys) -> String {
        let key = keys.key.keysym;
        match self {
            Compositor::Sway => {
                let mut parts = Vec::new();
                if keys.ctrl {
                    parts.push("Ctrl");
                }
                if keys.alt {
                    parts.push("Mod1");
                }
                if keys.shift {
                    parts.push("Shift");
                }
                if keys.super_key {
                    parts.push("Mod4");
                }
                parts.push(key);
                format!("bindsym {} exec {PICKER_COMMAND}", parts.join("+"))
            }
            Compositor::Hyprland => {
                let mut mods = Vec::new();
                if keys.ctrl {
                    mods.push("CTRL");
                }
                if keys.alt {
                    mods.push("ALT");
                }
                if keys.shift {
                    mods.push("SHIFT");
                }
                if keys.super_key {
                    mods.push("SUPER");
                }
                format!("bind = {}, {key}, exec, {PICKER_COMMAND}", mods.join(" "))
            }
            Compositor::Niri => {
                let mut parts = Vec::new();
                if keys.ctrl {
                    parts.push("Ctrl");
                }
                if keys.alt {
                    parts.push("Alt");
                }
                if keys.shift {
                    parts.push("Shift");
                }
                if keys.super_key {
                    parts.push("Super");
                }
                parts.push(key);
                let command = PICKER_COMMAND
                    .split(' ')
                    .map(|word| format!("\"{word}\""))
                    .collect::<Vec<_>>()
                    .join(" ");
                format!(
                    "binds {{\n    {} {{ spawn {command}; }}\n}}",
                    parts.join("+")
                )
            }
        }
    }

    fn managed_contents(self, keys: &Keys) -> String {
        let comment = self.comment();
        format!(
            "{comment} Quick Picker shortcut, managed by `wayexpand shortcut`.\n\
             {comment} Change it with `wayexpand shortcut set KEYS`; remove it with\n\
             {comment} `wayexpand shortcut remove`. Edits here are overwritten.\n{}\n",
            self.binding(keys)
        )
    }
}

/// A key combination reduced to comparable parts: modifier flags and the
/// lowercase key name. niri's `Mod` is Super or Alt depending on how niri
/// runs, so it is recorded as both possibilities.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Combo {
    ctrl: bool,
    alt: bool,
    shift: bool,
    super_key: bool,
    key: String,
}

impl Combo {
    fn of(keys: &Keys) -> Self {
        Combo {
            ctrl: keys.ctrl,
            alt: keys.alt,
            shift: keys.shift,
            super_key: keys.super_key,
            key: keys.key.keysym.to_ascii_lowercase(),
        }
    }

    /// Parse modifier names and a key. `None` for a combination with a
    /// modifier this does not know, which cannot equal ours.
    fn parse<'a>(modifiers: impl Iterator<Item = &'a str>, key: &str) -> Vec<Self> {
        let mut combo = Combo {
            ctrl: false,
            alt: false,
            shift: false,
            super_key: false,
            key: key.to_ascii_lowercase(),
        };
        let mut either_mod = false;
        for modifier in modifiers {
            match modifier.to_ascii_lowercase().as_str() {
                "" => {}
                "ctrl" | "control" => combo.ctrl = true,
                "alt" | "mod1" => combo.alt = true,
                "shift" => combo.shift = true,
                "super" | "mod4" | "win" | "logo" | "meta" => combo.super_key = true,
                "mod" => either_mod = true,
                _ => return Vec::new(),
            }
        }
        if !either_mod {
            return vec![combo];
        }
        let mut as_super = combo.clone();
        as_super.super_key = true;
        let mut as_alt = combo;
        as_alt.alt = true;
        vec![as_super, as_alt]
    }
}

/// Replace `$name` variables defined earlier in the file (Sway `set $mod
/// Mod4`, Hyprland `$mainMod = SUPER`).
fn expand_variables(text: &str, variables: &HashMap<String, String>) -> String {
    let mut text = text.to_owned();
    // Longest first, so `$mod` does not clobber `$modifier`.
    let mut names: Vec<&String> = variables.keys().collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    for name in names {
        text = text.replace(name.as_str(), &variables[name]);
    }
    text
}

fn strip_comment(line: &str, comment: &str) -> String {
    line.split(comment)
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Every key combination bound in one configuration file.
fn bound_combos(compositor: Compositor, text: &str) -> Vec<Combo> {
    let mut variables = HashMap::new();
    let mut combos = Vec::new();
    let mut niri_depth = 0usize;
    let mut in_niri_binds = false;
    for raw in text.lines() {
        let line = strip_comment(raw, compositor.comment());
        match compositor {
            Compositor::Sway => {
                let words: Vec<&str> = line.split_whitespace().collect();
                if let ["set", name, value, ..] = words.as_slice() {
                    variables.insert((*name).to_owned(), (*value).to_owned());
                    continue;
                }
                let line = expand_variables(&line, &variables);
                let mut words = line.split_whitespace();
                if !matches!(words.next(), Some("bindsym" | "bindcode")) {
                    continue;
                }
                if let Some(combo) = words.find(|word| !word.starts_with("--")) {
                    let mut parts: Vec<&str> = combo.split('+').collect();
                    if let Some(key) = parts.pop() {
                        combos.extend(Combo::parse(parts.into_iter(), key));
                    }
                }
            }
            Compositor::Hyprland => {
                let Some((left, right)) = line.split_once('=') else {
                    continue;
                };
                let left = left.trim();
                if left.starts_with('$') {
                    variables.insert(left.to_owned(), right.trim().to_owned());
                    continue;
                }
                if !left.starts_with("bind") {
                    continue;
                }
                let right = expand_variables(right, &variables);
                let mut fields = right.split(',');
                let (Some(mods), Some(key)) = (fields.next(), fields.next()) else {
                    continue;
                };
                combos.extend(Combo::parse(
                    mods.split(|c: char| c.is_whitespace() || c == '_'),
                    key.trim(),
                ));
            }
            Compositor::Niri => {
                if niri_depth == 0 && line.starts_with("binds") {
                    in_niri_binds = true;
                } else if in_niri_binds && niri_depth == 1 {
                    if let Some(combo) = line.split_whitespace().next() {
                        if line.contains('{') {
                            let mut parts: Vec<&str> = combo.split('+').collect();
                            if let Some(key) = parts.pop() {
                                combos.extend(Combo::parse(parts.into_iter(), key));
                            }
                        }
                    }
                }
                for character in line.chars() {
                    match character {
                        '{' => niri_depth += 1,
                        '}' => {
                            niri_depth = niri_depth.saturating_sub(1);
                            if niri_depth == 0 {
                                in_niri_binds = false;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    combos
}

/// Files a configuration includes directly, resolved against its
/// directory. Globs and unreadable entries are skipped.
fn included_files(compositor: Compositor, text: &str, directory: &Path) -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    text.lines()
        .filter_map(|raw| {
            let line = strip_comment(raw, compositor.comment());
            let path = match compositor {
                Compositor::Sway => line.strip_prefix("include ")?.trim(),
                Compositor::Hyprland => {
                    let (left, right) = line.split_once('=')?;
                    (left.trim() == "source").then_some(right.trim())?
                }
                Compositor::Niri => {
                    let rest = line.strip_prefix("include ")?.trim();
                    let rest = rest.strip_prefix("optional=true").unwrap_or(rest).trim();
                    rest.strip_prefix('"')?.strip_suffix('"')?
                }
            };
            let path = path.trim_matches(|c| c == '"' || c == '\'');
            if path.contains(['*', '?', '[', '$']) {
                return None;
            }
            let path = match (path.strip_prefix("~/"), &home) {
                (Some(rest), Some(home)) => home.join(rest),
                _ => PathBuf::from(path),
            };
            Some(if path.is_absolute() {
                path
            } else {
                directory.join(path)
            })
        })
        .collect()
}

/// Add the include line unless it is already present. `None` when the main
/// configuration already has it.
fn add_include(main: &str, include_line: &str) -> Option<String> {
    if main.lines().any(|line| line.contains(MARKER)) {
        return None;
    }
    let mut text = main.to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push('\n');
    text.push_str(include_line);
    text.push('\n');
    Some(text)
}

fn remove_include(main: &str) -> String {
    let mut text: String = main
        .split_inclusive('\n')
        .filter(|line| !line.contains(MARKER))
        .collect();
    // Drop the blank line add_include put before it.
    if text.ends_with("\n\n") {
        text.pop();
    }
    text
}

/// The shortcut in WayExpand's own file, if it has one.
fn shortcut_in(compositor: Compositor, managed: &str) -> Option<Keys> {
    let combo = bound_combos(compositor, managed).into_iter().next()?;
    let key = super::Key::from_keysym(&combo.key)?;
    Some(Keys {
        ctrl: combo.ctrl,
        alt: combo.alt,
        shift: combo.shift,
        super_key: combo.super_key,
        key,
    })
}

fn config_home() -> Result<PathBuf> {
    match std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        Some(path) if Path::new(&path).is_absolute() => Ok(PathBuf::from(path)),
        _ => {
            let home = std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .context("HOME is not set")?;
            Ok(PathBuf::from(home).join(".config"))
        }
    }
}

/// Write `contents` to `path` atomically, keeping `mode`.
fn write_atomically(path: &Path, contents: &str, mode: u32) -> Result<()> {
    let directory = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    let name = path
        .file_name()
        .with_context(|| format!("{} has no file name", path.display()))?;
    let temporary = directory.join(format!(
        ".{}.wayexpand-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .with_context(|| format!("cannot write {}", temporary.display()))?;
        file.write_all(contents.as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&temporary, path).with_context(|| format!("cannot replace {}", path.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

struct Files {
    compositor: Compositor,
    /// The main configuration, through any symlink.
    main: PathBuf,
    managed: PathBuf,
}

impl Files {
    fn locate(compositor: Compositor) -> Result<Self> {
        let home = config_home()?;
        let main = compositor.main_config(&home);
        if !main.exists() {
            bail!(
                "{} has no configuration file at {}. WayExpand does not create one, because it would replace {}'s defaults; add `{}` to your configuration by hand.",
                compositor.name(),
                main.display(),
                compositor.name(),
                compositor.binding(&Keys::parse(super::DEFAULT_SHORTCUT).expect("valid default")),
            );
        }
        let main = fs::canonicalize(&main)
            .with_context(|| format!("cannot resolve {}", main.display()))?;
        let managed = compositor.managed_file(&home);
        if managed.to_string_lossy().contains(['"', '\n', ' ', '\t']) {
            bail!(
                "the configuration path {} contains characters WayExpand will not write into an include line",
                managed.display()
            );
        }
        Ok(Files {
            compositor,
            main,
            managed,
        })
    }

    fn read_main(&self) -> Result<(String, u32)> {
        let text = fs::read_to_string(&self.main)
            .with_context(|| format!("cannot read {}", self.main.display()))?;
        let mode = fs::metadata(&self.main)?.permissions().mode() & 0o7777;
        Ok((text, mode))
    }

    /// Who already binds `keys`, outside WayExpand's own file.
    fn conflict(&self, keys: &Keys, main: &str) -> Option<PathBuf> {
        let wanted = Combo::of(keys);
        let directory = self.main.parent().unwrap_or(Path::new("/"));
        let mut sources = vec![(self.main.clone(), main.to_owned())];
        for path in included_files(self.compositor, main, directory) {
            if path == self.managed {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                sources.push((path, text));
            }
        }
        sources
            .into_iter()
            .find(|(_, text)| bound_combos(self.compositor, text).contains(&wanted))
            .map(|(path, _)| path)
    }

    fn validate(&self) -> Result<()> {
        let (program, args): (&str, Vec<&std::ffi::OsStr>) = match self.compositor {
            Compositor::Sway => ("sway", vec!["--validate".as_ref(), "--config".as_ref()]),
            Compositor::Niri => ("niri", vec!["validate".as_ref(), "--config".as_ref()]),
            Compositor::Hyprland => return Ok(()),
        };
        let output = Command::new(program)
            .args(args)
            .arg(&self.main)
            .output()
            .with_context(|| format!("cannot run `{program}` to check the configuration"))?;
        if !output.status.success() {
            bail!(
                "{} rejected the configuration with the shortcut: {}",
                self.compositor.name(),
                String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .last()
                    .unwrap_or("no details")
            );
        }
        Ok(())
    }

    fn reload(&self) {
        // niri reloads changed configuration files by itself. Sway needs to
        // be asked, and so does Hyprland when its autoreload is off.
        match self.compositor {
            Compositor::Sway => {
                let _ = Command::new("swaymsg").arg("reload").output();
            }
            Compositor::Hyprland => {
                let _ = Command::new("hyprctl").arg("reload").output();
            }
            Compositor::Niri => {}
        }
    }
}

pub(super) fn current(compositor: Compositor) -> Result<Option<Keys>> {
    let managed = compositor.managed_file(&config_home()?);
    match fs::read_to_string(&managed) {
        Ok(text) => Ok(shortcut_in(compositor, &text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", managed.display())),
    }
}

pub(super) fn set(compositor: Compositor, keys: &Keys) -> Result<()> {
    let files = Files::locate(compositor)?;
    let (main, mode) = files.read_main()?;
    if let Some(owner) = files.conflict(keys, &main) {
        bail!(
            "{} is already bound in {}. Choose another, for example `wayexpand shortcut set Ctrl+Alt+Period`.",
            keys.display(),
            owner.display()
        );
    }
    let previous_managed = fs::read_to_string(&files.managed).ok();
    write_atomically(&files.managed, &compositor.managed_contents(keys), 0o644)?;
    let edited = add_include(&main, &compositor.include_line(&files.managed));
    if let Some(edited) = &edited {
        let backup = files.main.with_file_name(format!(
            "{}.wayexpand-backup",
            files
                .main
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
        write_atomically(&backup, &main, mode)?;
        write_atomically(&files.main, edited, mode)?;
    }
    if let Err(error) = files.validate() {
        if edited.is_some() {
            let _ = write_atomically(&files.main, &main, mode);
        }
        match previous_managed {
            Some(previous) => {
                let _ = write_atomically(&files.managed, &previous, 0o644);
            }
            None => {
                let _ = fs::remove_file(&files.managed);
            }
        }
        return Err(error.context("the previous configuration was restored"));
    }
    files.reload();
    Ok(())
}

pub(super) fn remove(compositor: Compositor) -> Result<()> {
    let files = Files::locate(compositor)?;
    let (main, mode) = files.read_main()?;
    let edited = remove_include(&main);
    if edited != main {
        write_atomically(&files.main, &edited, mode)?;
    }
    match fs::remove_file(&files.managed) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot remove {}", files.managed.display()))
        }
    }
    files.reload();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(spec: &str) -> Keys {
        Keys::parse(spec).unwrap()
    }

    #[test]
    fn each_compositor_gets_its_own_binding_syntax() {
        let default = keys("Ctrl+Alt+Space");
        assert_eq!(
            Compositor::Sway.binding(&default),
            "bindsym Ctrl+Mod1+space exec wayexpand-gui --picker"
        );
        assert_eq!(
            Compositor::Hyprland.binding(&default),
            "bind = CTRL ALT, space, exec, wayexpand-gui --picker"
        );
        assert_eq!(
            Compositor::Niri.binding(&default),
            "binds {\n    Ctrl+Alt+space { spawn \"wayexpand-gui\" \"--picker\"; }\n}"
        );
    }

    #[test]
    fn the_managed_file_reads_back_as_the_shortcut_it_holds() {
        for compositor in [Compositor::Sway, Compositor::Hyprland, Compositor::Niri] {
            for spec in ["Ctrl+Alt+Space", "Super+Period", "Ctrl+Shift+K", "Alt+F5"] {
                let contents = compositor.managed_contents(&keys(spec));
                assert_eq!(
                    shortcut_in(compositor, &contents),
                    Some(keys(spec)),
                    "{compositor:?} {spec}"
                );
            }
        }
    }

    #[test]
    fn existing_bindings_are_found_through_variables_and_aliases() {
        let sway = "set $mod Mod4\nset $alt Mod1\n# bindsym Ctrl+Mod1+space exec nothing\nbindsym $mod+t exec foot\nbindsym --release Ctrl+$alt+space exec other\n";
        let found = bound_combos(Compositor::Sway, sway);
        assert!(found.contains(&Combo::of(&keys("Super+T"))));
        assert!(found.contains(&Combo::of(&keys("Ctrl+Alt+Space"))));

        let hypr = "$mainMod = SUPER\nbind = $mainMod, period, exec, emoji\nbindl = CTRL_ALT, space, exec, other\n# bind = CTRL, k, exec, commented\n";
        let found = bound_combos(Compositor::Hyprland, hypr);
        assert!(found.contains(&Combo::of(&keys("Super+Period"))));
        assert!(found.contains(&Combo::of(&keys("Ctrl+Alt+Space"))));
        assert!(!found.contains(&Combo::of(&keys("Ctrl+K"))));

        let niri = "input {\n    keyboard { xkb { layout \"us\"; } }\n}\nbinds {\n    Mod+T hotkey-overlay-title=\"Terminal\" { spawn \"foot\"; }\n    Ctrl+Alt+Space { spawn \"other\"; }\n    // Ctrl+K { spawn \"x\"; }\n}\n";
        let found = bound_combos(Compositor::Niri, niri);
        // niri's Mod is Super or Alt depending on how niri runs.
        assert!(found.contains(&Combo::of(&keys("Super+T"))));
        assert!(found.contains(&Combo::of(&keys("Alt+T"))));
        assert!(found.contains(&Combo::of(&keys("Ctrl+Alt+Space"))));
        assert!(!found.contains(&Combo::of(&keys("Ctrl+K"))));
    }

    #[test]
    fn the_include_is_added_once_and_removed_exactly() {
        let managed = Path::new("/home/a/.config/sway/wayexpand-shortcut.conf");
        let line = Compositor::Sway.include_line(managed);
        let original = "set $mod Mod4\nbindsym $mod+Return exec foot";
        let added = add_include(original, &line).unwrap();
        assert!(added.ends_with(&format!("{line}\n")));
        assert_eq!(add_include(&added, &line), None, "never added twice");
        assert_eq!(remove_include(&added), format!("{original}\n"));
        assert_eq!(remove_include(original), original, "nothing else touched");
    }

    #[test]
    fn includes_resolve_against_the_configuration_directory() {
        let directory = Path::new("/home/a/.config/niri");
        let found = included_files(
            Compositor::Niri,
            "include \"binds.kdl\"\ninclude optional=true \"/etc/niri/extra.kdl\"\n// include \"off.kdl\"\n",
            directory,
        );
        assert_eq!(
            found,
            vec![
                directory.join("binds.kdl"),
                PathBuf::from("/etc/niri/extra.kdl")
            ]
        );
        let found = included_files(
            Compositor::Hyprland,
            "source = ./keys.conf\nsource = ~/x/*.conf\n",
            Path::new("/c/hypr"),
        );
        assert_eq!(found, vec![PathBuf::from("/c/hypr/./keys.conf")]);
    }

    #[test]
    fn set_and_remove_edit_only_wayexpands_lines_and_refuse_conflicts() {
        let directory =
            std::env::temp_dir().join(format!("wx-shortcut-{}-{}", std::process::id(), line!()));
        let config = directory.join("hypr");
        fs::create_dir_all(&config).unwrap();
        let main = config.join("hyprland.conf");
        let original = "$mainMod = SUPER\nbind = $mainMod, period, exec, emoji\n";
        fs::write(&main, original).unwrap();
        fs::set_permissions(&main, fs::Permissions::from_mode(0o600)).unwrap();
        let files = Files {
            compositor: Compositor::Hyprland,
            main: main.clone(),
            managed: config.join("wayexpand-shortcut.conf"),
        };
        // Super+Period is taken in the main configuration.
        assert_eq!(
            files.conflict(&keys("Super+Period"), original),
            Some(main.clone())
        );
        assert_eq!(files.conflict(&keys("Ctrl+Alt+Space"), original), None);

        write_atomically(
            &files.managed,
            &Compositor::Hyprland.managed_contents(&keys("Ctrl+Alt+Space")),
            0o644,
        )
        .unwrap();
        let edited =
            add_include(original, &Compositor::Hyprland.include_line(&files.managed)).unwrap();
        write_atomically(&main, &edited, 0o600).unwrap();
        assert_eq!(
            fs::metadata(&main).unwrap().permissions().mode() & 0o777,
            0o600,
            "permissions are kept"
        );
        // WayExpand's own file is not a conflict for a later `set`.
        assert_eq!(files.conflict(&keys("Ctrl+Alt+Space"), &edited), None);

        let text = fs::read_to_string(&main).unwrap();
        write_atomically(&main, &remove_include(&text), 0o600).unwrap();
        assert_eq!(fs::read_to_string(&main).unwrap(), original);
        fs::remove_dir_all(&directory).unwrap();
    }
}
