//! Quick Picker shortcuts for compositors configured by text files: Sway,
//! Hyprland and niri.
//!
//! The binding lives in a file WayExpand owns beside the compositor's main
//! configuration (`wayexpand-shortcut.conf`, or `.kdl` for niri). The main
//! configuration gains one include line, marked with a comment, the first
//! time; nothing else in it is touched, and `remove` deletes only that line
//! and the owned file.
//!
//! - A key combination already bound is refused, never overridden. The scan
//!   follows the main configuration and every file it includes, nested and
//!   through filename patterns, in order and with variables carried across
//!   files; on Hyprland it also asks the running compositor for the bindings
//!   it has loaded. When a conflict cannot be ruled out (an unreadable file,
//!   an include that cannot be resolved, a keycode binding with the same
//!   modifiers, malformed syntax), nothing is written and the binding is
//!   given for manual setup.
//! - The edit is a transaction: every changed file is restored if any step
//!   or the validation fails, and the error says whether restoring worked.
//!   A WayExpand-named file WayExpand did not write is never overwritten or
//!   removed.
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

use super::{Keys, ShortcutState, PICKER_COMMAND};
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

    /// The first line of WayExpand's own file, by which it is recognized.
    fn managed_header(self) -> String {
        format!(
            "{} Quick Picker shortcut, managed by `wayexpand shortcut`.\n",
            self.comment()
        )
    }

    fn managed_contents(self, keys: &Keys) -> String {
        let comment = self.comment();
        format!(
            "{}{comment} Change it with `wayexpand shortcut set KEYS`; remove it with\n\
             {comment} `wayexpand shortcut remove`. Edits here are overwritten.\n{}\n",
            self.managed_header(),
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

impl Combo {
    fn same_modifiers(&self, other: &Combo) -> bool {
        (self.ctrl, self.alt, self.shift, self.super_key)
            == (other.ctrl, other.alt, other.shift, other.super_key)
    }
}

/// Replace `$name` variables defined so far (Sway `set $mod Mod4`, Hyprland
/// `$mainMod = SUPER`), including those set in files included earlier.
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

fn split_combo(combo: &str) -> (Vec<&str>, &str) {
    let mut parts: Vec<&str> = combo.split('+').collect();
    let key = parts.pop().unwrap_or_default();
    (parts, key)
}

/// Includes nested deeper than this, or more included files than
/// `MAX_INCLUDED_FILES`, make a conflict impossible to rule out.
const MAX_INCLUDE_DEPTH: usize = 8;
const MAX_INCLUDED_FILES: usize = 256;

/// A scan of the effective configuration: the main file and, in order,
/// every file it includes, with variables carried across files the way the
/// compositor reads them. `Err` means a conflict cannot be ruled out (an
/// unreadable file, an include WayExpand cannot resolve, a keycode binding
/// with the same modifiers, malformed syntax), so nothing may be written.
struct Scan<'a> {
    compositor: Compositor,
    /// The combination looked for; `None` collects every one into `found`.
    wanted: Option<Combo>,
    found: Vec<Combo>,
    /// WayExpand's own file, never a conflict.
    managed: &'a Path,
    home: Option<PathBuf>,
    variables: HashMap<String, String>,
    visited: std::collections::HashSet<PathBuf>,
    files: usize,
}

type ScanResult = std::result::Result<Option<String>, String>;

impl<'a> Scan<'a> {
    fn new(compositor: Compositor, wanted: Option<Combo>, managed: &'a Path) -> Self {
        Scan {
            compositor,
            wanted,
            found: Vec::new(),
            managed,
            home: std::env::var_os("HOME").map(PathBuf::from),
            variables: HashMap::new(),
            visited: Default::default(),
            files: 0,
        }
    }

    /// Where `combos` (bound in `path`) holds the wanted combination.
    fn bound(&mut self, path: &Path, combos: Vec<Combo>) -> Option<String> {
        match &self.wanted {
            None => {
                self.found.extend(combos);
                None
            }
            Some(wanted) => combos.contains(wanted).then(|| path.display().to_string()),
        }
    }

    /// A keycode binding cannot be compared with a key name; with the same
    /// modifiers it may be the same key.
    fn keycode(&self, path: &Path, modifiers: Vec<&str>) -> std::result::Result<(), String> {
        let Some(wanted) = &self.wanted else {
            return Ok(());
        };
        if Combo::parse(modifiers.into_iter(), "")
            .iter()
            .any(|combo| combo.same_modifiers(wanted))
        {
            return Err(format!(
                "{} binds a key by its keycode with the same modifiers, which WayExpand cannot compare with {}",
                path.display(),
                wanted.key
            ));
        }
        Ok(())
    }

    fn file(&mut self, path: &Path, text: &str, depth: usize) -> ScanResult {
        if self.compositor == Compositor::Niri {
            return self.niri_file(path, text, depth);
        }
        for raw in text.lines() {
            let line = strip_comment(raw, self.compositor.comment());
            if line.is_empty() {
                continue;
            }
            match self.compositor {
                Compositor::Sway => {
                    let words: Vec<&str> = line.split_whitespace().collect();
                    if let ["set", name, value @ ..] = words.as_slice() {
                        let value = expand_variables(&value.join(" "), &self.variables);
                        self.variables.insert((*name).to_owned(), value);
                        continue;
                    }
                    let line = expand_variables(&line, &self.variables);
                    if let Some(spec) = line
                        .strip_prefix("include")
                        .filter(|rest| rest.starts_with(char::is_whitespace))
                    {
                        if let Some(owner) = self.include(path, spec, depth)? {
                            return Ok(Some(owner));
                        }
                        continue;
                    }
                    let mut words = line.split_whitespace();
                    let command = words.next().unwrap_or_default();
                    if !matches!(command, "bindsym" | "bindcode") {
                        continue;
                    }
                    let Some(combo) = words.find(|word| !word.starts_with("--")) else {
                        continue;
                    };
                    let (modifiers, key) = split_combo(combo);
                    if command == "bindcode" {
                        self.keycode(path, modifiers)?;
                    } else if let Some(owner) =
                        self.bound(path, Combo::parse(modifiers.into_iter(), key))
                    {
                        return Ok(Some(owner));
                    }
                }
                Compositor::Hyprland => {
                    let Some((left, right)) = line.split_once('=') else {
                        continue;
                    };
                    let left = left.trim();
                    let right = expand_variables(right.trim(), &self.variables);
                    if left.starts_with('$') {
                        self.variables.insert(left.to_owned(), right);
                        continue;
                    }
                    if left == "source" {
                        if let Some(owner) = self.include(path, &right, depth)? {
                            return Ok(Some(owner));
                        }
                        continue;
                    }
                    if !left.starts_with("bind") {
                        continue;
                    }
                    let mut fields = right.split(',');
                    let (Some(modifiers), Some(key)) = (fields.next(), fields.next()) else {
                        continue;
                    };
                    let modifiers: Vec<&str> = modifiers
                        .split(|c: char| c.is_whitespace() || c == '_')
                        .collect();
                    let key = key.trim();
                    if key.starts_with("code:") {
                        self.keycode(path, modifiers)?;
                    } else if let Some(owner) =
                        self.bound(path, Combo::parse(modifiers.into_iter(), key))
                    {
                        return Ok(Some(owner));
                    }
                }
                Compositor::Niri => unreachable!("handled above"),
            }
        }
        Ok(None)
    }

    /// niri's KDL: `binds` children anywhere in the block (one per line or
    /// several on one line), and top-level `include` statements.
    fn niri_file(&mut self, path: &Path, text: &str, depth: usize) -> ScanResult {
        let tokens =
            niri_tokens(text).map_err(|why| format!("cannot read {}: {why}", path.display()))?;
        let mut open: Vec<String> = Vec::new();
        let mut statement: Vec<NiriToken> = Vec::new();
        for token in tokens.into_iter().chain([NiriToken::End]) {
            match token {
                NiriToken::Open => {
                    let name = match statement.first() {
                        Some(NiriToken::Word(name) | NiriToken::Text(name)) => name.clone(),
                        _ => String::new(),
                    };
                    if open.len() == 1 && open[0] == "binds" {
                        let (modifiers, key) = split_combo(&name);
                        if let Some(owner) =
                            self.bound(path, Combo::parse(modifiers.into_iter(), key))
                        {
                            return Ok(Some(owner));
                        }
                    }
                    open.push(name);
                    statement.clear();
                }
                NiriToken::Close => {
                    if open.pop().is_none() {
                        return Err(format!("{} has an unmatched `}}`", path.display()));
                    }
                    statement.clear();
                }
                NiriToken::End => {
                    if open.is_empty()
                        && matches!(statement.first(), Some(NiriToken::Word(word)) if word == "include")
                    {
                        let Some(NiriToken::Text(spec)) = statement.last() else {
                            return Err(format!(
                                "{} has an include WayExpand cannot read",
                                path.display()
                            ));
                        };
                        let spec = spec.clone();
                        if let Some(owner) = self.include(path, &spec, depth)? {
                            return Ok(Some(owner));
                        }
                    }
                    statement.clear();
                }
                token => statement.push(token),
            }
        }
        if !open.is_empty() {
            return Err(format!("{} has an unclosed `{{`", path.display()));
        }
        Ok(None)
    }

    /// Scan the files an include names. A file that does not exist binds
    /// nothing; one that cannot be read, or an include that cannot be
    /// resolved, makes the result uncertain.
    fn include(&mut self, from: &Path, spec: &str, depth: usize) -> ScanResult {
        let spec = spec.trim().trim_matches(|c| c == '"' || c == '\'');
        if spec.contains('$') {
            return Err(format!(
                "{} includes `{spec}`, whose variables WayExpand cannot resolve",
                from.display()
            ));
        }
        let path = match (spec.strip_prefix("~/"), &self.home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(spec),
        };
        let path = if path.is_absolute() {
            path
        } else {
            from.parent().unwrap_or(Path::new("/")).join(path)
        };
        let managed = fs::canonicalize(self.managed).unwrap_or_else(|_| self.managed.into());
        for path in expand_glob(&path)? {
            let canonical = match fs::canonicalize(&path) {
                Ok(canonical) => canonical,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
            };
            if canonical == managed || path == self.managed {
                continue;
            }
            if !self.visited.insert(canonical.clone()) {
                continue;
            }
            self.files += 1;
            if depth + 1 > MAX_INCLUDE_DEPTH || self.files > MAX_INCLUDED_FILES {
                return Err(format!(
                    "{} is nested too deep among the included files to check",
                    path.display()
                ));
            }
            let text = match fs::read_to_string(&canonical) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
            };
            if let Some(owner) = self.file(&canonical, &text, depth + 1)? {
                return Ok(Some(owner));
            }
        }
        Ok(None)
    }
}

/// The files a path names, expanding `*` and `?` in its last component.
/// Wildcards elsewhere, or character classes, cannot be checked.
fn expand_glob(path: &Path) -> std::result::Result<Vec<PathBuf>, String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = path.parent().unwrap_or(Path::new("/"));
    let wild = |text: &str| text.contains(['*', '?', '[', ']', '{', '}']);
    if wild(&parent.to_string_lossy()) || name.contains(['[', ']', '{', '}']) {
        return Err(format!(
            "the include `{}` uses a pattern WayExpand cannot expand",
            path.display()
        ));
    }
    if !wild(&name) {
        return Ok(vec![path.to_path_buf()]);
    }
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot list {}: {error}", parent.display())),
    };
    let mut matches = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot list {}: {error}", parent.display()))?;
        let file = entry.file_name().to_string_lossy().into_owned();
        if file.starts_with('.') && !name.starts_with('.') {
            continue;
        }
        if wildcard_matches(name.as_bytes(), file.as_bytes()) {
            matches.push(entry.path());
        }
    }
    matches.sort();
    Ok(matches)
}

fn wildcard_matches(pattern: &[u8], text: &[u8]) -> bool {
    match (pattern.first(), text.first()) {
        (None, None) => true,
        (Some(b'*'), _) => {
            wildcard_matches(&pattern[1..], text)
                || (!text.is_empty() && wildcard_matches(pattern, &text[1..]))
        }
        (Some(b'?'), Some(_)) => wildcard_matches(&pattern[1..], &text[1..]),
        (Some(p), Some(t)) if p == t => wildcard_matches(&pattern[1..], &text[1..]),
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NiriToken {
    Word(String),
    Text(String),
    Open,
    Close,
    /// `;` or the end of a line: the end of a node.
    End,
}

/// Split KDL into the tokens the scan needs, dropping comments.
fn niri_tokens(text: &str) -> std::result::Result<Vec<NiriToken>, String> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
                tokens.push(NiriToken::End);
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut depth = 1usize;
                let mut previous = '\0';
                while depth > 0 {
                    let Some(c) = chars.next() else {
                        return Err("an unclosed block comment".into());
                    };
                    match (previous, c) {
                        ('/', '*') => {
                            depth += 1;
                            previous = '\0';
                            continue;
                        }
                        ('*', '/') => {
                            depth -= 1;
                            previous = '\0';
                            continue;
                        }
                        _ => {}
                    }
                    previous = c;
                }
            }
            // A slashdash comments out the next node; counting it anyway
            // can only refuse more.
            '/' if chars.peek() == Some(&'-') => {
                chars.next();
            }
            '"' => {
                let mut value = String::new();
                loop {
                    match chars.next() {
                        None => return Err("an unclosed string".into()),
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c) => value.push(c),
                            None => return Err("an unclosed string".into()),
                        },
                        Some(c) => value.push(c),
                    }
                }
                tokens.push(NiriToken::Text(value));
            }
            '{' => tokens.push(NiriToken::Open),
            '}' => tokens.push(NiriToken::Close),
            ';' | '\n' => tokens.push(NiriToken::End),
            '\\' => {
                // A line continuation: the node goes on.
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() => {}
            c => {
                let mut word = String::from(c);
                while let Some(&next) = chars.peek() {
                    if next.is_whitespace() || matches!(next, '{' | '}' | ';' | '"') {
                        break;
                    }
                    word.push(next);
                    chars.next();
                }
                if (word == "r" || word.starts_with("r#")) && chars.peek() == Some(&'"') {
                    return Err("a raw string".into());
                }
                tokens.push(NiriToken::Word(word));
            }
        }
    }
    Ok(tokens)
}

/// Hyprland's modifier mask bits (`hyprctl binds`).
const HYPR_SHIFT: u64 = 1;
const HYPR_CTRL: u64 = 4;
const HYPR_ALT: u64 = 8;
const HYPR_SUPER: u64 = 64;

/// The bindings a running Hyprland has loaded, which also covers sources,
/// plugins and `hyprctl keyword` bindings the file scan cannot see. A reply
/// that is not a list of bindings cannot rule a conflict out.
fn hyprland_loaded_binding(wanted: &Combo, binds: &serde_json::Value) -> ScanResult {
    let Some(binds) = binds.as_array() else {
        return Err("Hyprland's list of loaded bindings could not be read".into());
    };
    for bind in binds {
        let field = |name| bind.get(name).and_then(serde_json::Value::as_str);
        if field("dispatcher") == Some("exec") && field("arg") == Some(PICKER_COMMAND) {
            continue;
        }
        let mask = bind
            .get("modmask")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or_default();
        if mask & !(HYPR_SHIFT | HYPR_CTRL | HYPR_ALT | HYPR_SUPER) != 0 {
            continue;
        }
        let combo = Combo {
            ctrl: mask & HYPR_CTRL != 0,
            alt: mask & HYPR_ALT != 0,
            shift: mask & HYPR_SHIFT != 0,
            super_key: mask & HYPR_SUPER != 0,
            key: field("key").unwrap_or_default().to_ascii_lowercase(),
        };
        if !combo.same_modifiers(wanted) {
            continue;
        }
        if combo.key.is_empty() {
            if bind
                .get("keycode")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or_default()
                != 0
            {
                return Err(
                    "Hyprland has a keycode binding with the same modifiers, which WayExpand cannot compare"
                        .into(),
                );
            }
            continue;
        }
        if combo.key == wanted.key {
            return Ok(Some("Hyprland's loaded configuration".into()));
        }
    }
    Ok(None)
}

fn hyprland_binds() -> std::result::Result<serde_json::Value, String> {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return Err(
            "this session has no running Hyprland to ask (HYPRLAND_INSTANCE_SIGNATURE is unset)"
                .into(),
        );
    }
    hyprland_binds_from(Command::new("hyprctl").args(["-j", "binds"]).output())
}

/// The loaded bindings from `hyprctl -j binds`. `Err` when hyprctl cannot
/// run, fails, or replies with something that is not JSON.
fn hyprland_binds_from(
    output: std::io::Result<std::process::Output>,
) -> std::result::Result<serde_json::Value, String> {
    let output = output.map_err(|error| format!("`hyprctl -j binds` cannot run: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "`hyprctl -j binds` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| "`hyprctl -j binds` gave a reply WayExpand cannot read".into())
}

/// Bindings can be added to a running Hyprland outside every file, so a
/// Hyprland that cannot be asked makes the result uncertain.
fn hyprland_runtime_conflict(wanted: &Combo) -> ScanResult {
    hyprland_loaded_binding(wanted, &hyprland_binds()?)
}

/// Whether Hyprland's loaded bindings include WayExpand's picker binding for
/// `wanted`.
fn hyprland_has_picker_binding(wanted: &Combo, binds: &serde_json::Value) -> bool {
    binds.as_array().is_some_and(|binds| {
        binds.iter().any(|bind| {
            let field = |name| bind.get(name).and_then(serde_json::Value::as_str);
            let mask = bind
                .get("modmask")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or_default();
            field("dispatcher") == Some("exec")
                && field("arg") == Some(PICKER_COMMAND)
                && mask == hyprland_mask(wanted)
                && field("key").map(str::to_ascii_lowercase).as_deref() == Some(&wanted.key)
        })
    })
}

fn hyprland_mask(combo: &Combo) -> u64 {
    [
        (combo.shift, HYPR_SHIFT),
        (combo.ctrl, HYPR_CTRL),
        (combo.alt, HYPR_ALT),
        (combo.super_key, HYPR_SUPER),
    ]
    .iter()
    .filter(|(held, _)| *held)
    .map(|(_, bit)| bit)
    .sum()
}

/// Add the include line unless it is already present. `None` when the main
/// configuration already has it.
fn add_include(main: &str, include_line: &str) -> Option<String> {
    if has_include(main) {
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

fn has_include(main: &str) -> bool {
    main.lines().any(|line| line.contains(MARKER))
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

/// Whether WayExpand wrote this file: it starts with WayExpand's header.
fn is_owned(compositor: Compositor, managed: &str) -> bool {
    managed.starts_with(&compositor.managed_header())
}

/// The shortcut in WayExpand's own file, if it has one.
fn shortcut_in(compositor: Compositor, managed: &str) -> Option<Keys> {
    let mut scan = Scan::new(compositor, None, Path::new(""));
    scan.file(Path::new("managed"), managed, MAX_INCLUDE_DEPTH)
        .ok()?;
    let combo = scan.found.into_iter().next()?;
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

/// The file operations a configuration edit makes, so tests can make any
/// of them fail.
trait ConfigFs {
    fn write(&self, path: &Path, contents: &str, mode: u32) -> Result<()>;
    fn remove(&self, path: &Path) -> Result<()>;
}

struct RealFs;

impl ConfigFs for RealFs {
    fn write(&self, path: &Path, contents: &str, mode: u32) -> Result<()> {
        write_atomically(path, contents, mode)
    }

    fn remove(&self, path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("cannot remove {}", path.display())),
        }
    }
}

/// How to undo one change, and what the change left in the file (`None`
/// when it removed the file). The undo is applied only while the file still
/// holds exactly that, so another program's later edit is never reverted.
enum Undo {
    Restore {
        path: PathBuf,
        contents: String,
        mode: u32,
        written: Option<String>,
    },
    Remove {
        path: PathBuf,
        written: String,
    },
}

/// A configuration edit: every change is recorded with how to undo it, so
/// a failure at any step (or a failed validation) restores every file the
/// edit changed, and reports whether that worked.
struct Transaction<'a> {
    fs: &'a dyn ConfigFs,
    undo: Vec<Undo>,
}

impl<'a> Transaction<'a> {
    fn new(fs: &'a dyn ConfigFs) -> Self {
        Transaction {
            fs,
            undo: Vec::new(),
        }
    }

    /// Write `path`, which held `previous` (contents and mode) or nothing.
    fn write(
        &mut self,
        path: &Path,
        contents: &str,
        mode: u32,
        previous: Option<(String, u32)>,
    ) -> Result<()> {
        // Another program may have changed the file since it was read; an
        // atomic replace would silently drop that edit.
        unchanged_since_read(path, previous.as_ref().map(|(text, _)| text.as_str()))?;
        self.fs.write(path, contents, mode)?;
        self.undo.push(match previous {
            Some((previous, mode)) => Undo::Restore {
                path: path.into(),
                contents: previous,
                mode,
                written: Some(contents.to_owned()),
            },
            None => Undo::Remove {
                path: path.into(),
                written: contents.to_owned(),
            },
        });
        Ok(())
    }

    fn remove(&mut self, path: &Path, previous: (String, u32)) -> Result<()> {
        unchanged_since_read(path, Some(&previous.0))?;
        self.fs.remove(path)?;
        self.undo.push(Undo::Restore {
            path: path.into(),
            contents: previous.0,
            mode: previous.1,
            written: None,
        });
        Ok(())
    }

    /// Undo every recorded change, newest first, and turn `error` into one
    /// that says truthfully what state the files are in.
    fn fail(self, error: anyhow::Error, backup: Option<&Path>) -> anyhow::Error {
        if self.undo.is_empty() {
            return error.context("nothing was changed");
        }
        let mut failures = Vec::new();
        let mut left = Vec::new();
        for undo in self.undo.into_iter().rev() {
            let (path, written) = match &undo {
                Undo::Restore { path, written, .. } => (path, written.as_deref()),
                Undo::Remove { path, written } => (path, Some(written.as_str())),
            };
            match read_with_mode(path) {
                Ok(current) if current.as_ref().map(|(text, _)| text.as_str()) == written => {}
                Ok(_) => {
                    left.push(path.display().to_string());
                    continue;
                }
                Err(failure) => {
                    failures.push(format!("{failure:#}"));
                    continue;
                }
            }
            let result = match &undo {
                Undo::Restore {
                    path,
                    contents,
                    mode,
                    ..
                } => self.fs.write(path, contents, *mode),
                Undo::Remove { path, .. } => self.fs.remove(path),
            };
            if let Err(failure) = result {
                failures.push(format!("{failure:#}"));
            }
        }
        if !left.is_empty() {
            failures.push(format!(
                "{} changed after WayExpand wrote it, so WayExpand left it as it is",
                left.join(" and ")
            ));
        }
        if failures.is_empty() {
            return error.context("the previous configuration was restored");
        }
        let saved = backup
            .map(|backup| {
                format!(
                    "; the original main configuration is saved at {}",
                    backup.display()
                )
            })
            .unwrap_or_default();
        error.context(format!(
            "restoring the previous configuration also failed ({}){saved}",
            failures.join("; ")
        ))
    }
}

/// Refuse to replace `path` unless it still holds `expected` (`None`: no
/// file), as read at the start of the edit.
fn unchanged_since_read(path: &Path, expected: Option<&str>) -> Result<()> {
    let current = read_with_mode(path)?;
    if current.as_ref().map(|(text, _)| text.as_str()) != expected {
        bail!(
            "{} changed while WayExpand was editing it, so WayExpand did not overwrite it; try again",
            path.display()
        );
    }
    Ok(())
}

/// Held for the whole of a shortcut edit, so two WayExpand processes never
/// edit the configuration at once. The kernel releases it if the process
/// exits.
struct EditLock(fs::File);

impl EditLock {
    fn acquire(path: &Path) -> Result<Self> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .with_context(|| format!("cannot open the shortcut edit lock {}", path.display()))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
            bail!(
                "the shortcut edit lock {} is not a regular file of yours",
                path.display()
            );
        }
        // SAFETY: the descriptor is open for the duration of the call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
                bail!("another WayExpand shortcut change is in progress; nothing was changed");
            }
            return Err(error).context("cannot lock the shortcut configuration");
        }
        Ok(EditLock(file))
    }
}

impl Drop for EditLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // An flock belongs to the open file description. A process spawned
        // by any thread while the lock is held keeps a copy of it until it
        // execs, so closing our descriptor alone could leave the lock held
        // and refuse the next edit. LOCK_UN releases it for every copy.
        // SAFETY: flock on a descriptor this lock owns.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn read_with_mode(path: &Path) -> Result<Option<(String, u32)>> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let mode = fs::metadata(path)?.permissions().mode() & 0o7777;
            Ok(Some((text, mode)))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

struct Files {
    compositor: Compositor,
    /// The main configuration, through any symlink.
    main: PathBuf,
    managed: PathBuf,
    /// Serializes WayExpand's own edits.
    lock: PathBuf,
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
        let lock = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| managed.parent().unwrap_or(Path::new("/")).into())
            .join(format!(
                ".wayexpand-{}-shortcut.lock",
                compositor.name().to_ascii_lowercase()
            ));
        Ok(Files {
            compositor,
            main,
            managed,
            lock,
        })
    }

    fn backup(&self) -> PathBuf {
        self.main.with_file_name(format!(
            "{}.wayexpand-backup",
            self.main
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        ))
    }

    /// WayExpand's own file, refusing one WayExpand did not write.
    fn read_managed(&self) -> Result<Option<(String, u32)>> {
        let managed = read_with_mode(&self.managed)?;
        if let Some((text, _)) = &managed {
            if !is_owned(self.compositor, text) {
                bail!(
                    "{} exists but was not written by WayExpand; move it away to let WayExpand manage the shortcut",
                    self.managed.display()
                );
            }
        }
        Ok(managed)
    }

    /// Who already binds `keys` outside WayExpand's own file: the main
    /// configuration, every file it includes, and (on Hyprland) the
    /// bindings Hyprland has loaded. `Err` when that cannot be ruled out.
    fn conflict(
        &self,
        keys: &Keys,
        main: &str,
        runtime: &dyn Fn(&Combo) -> ScanResult,
    ) -> ScanResult {
        let wanted = Combo::of(keys);
        let mut scan = Scan::new(self.compositor, Some(wanted.clone()), &self.managed);
        scan.visited.insert(self.main.clone());
        if let Some(owner) = scan.file(&self.main, main, 0)? {
            return Ok(Some(owner));
        }
        runtime(&wanted)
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

    /// Ask the compositor to read the edited configuration. niri reloads
    /// changed files by itself.
    fn reload(&self) -> Result<()> {
        let (program, arg) = match self.compositor {
            Compositor::Sway => ("swaymsg", "reload"),
            Compositor::Hyprland => ("hyprctl", "reload"),
            Compositor::Niri => return Ok(()),
        };
        let output = Command::new(program)
            .arg(arg)
            .output()
            .with_context(|| format!("cannot run `{program} {arg}`"))?;
        if !output.status.success() {
            bail!(
                "`{program} {arg}` failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(())
    }

    /// Reload the compositor and check that the running compositor has the
    /// shortcut: Hyprland lists the binding among those it loaded, and the
    /// configuration Sway loaded has WayExpand's include (a Sway started
    /// with `-c` reads another file). niri reloads on its own and cannot be
    /// asked.
    fn activate(&self, keys: &Keys) -> ShortcutState {
        if let Err(error) = self.reload() {
            return ShortcutState::SavedPendingReload {
                reason: format!("{error:#}"),
            };
        }
        let unverified = |reason: String| ShortcutState::SavedUnverified { reason };
        match self.compositor {
            Compositor::Hyprland => match hyprland_binds() {
                Ok(binds) if hyprland_has_picker_binding(&Combo::of(keys), &binds) => {
                    ShortcutState::Active
                }
                Ok(_) => unverified(
                    "Hyprland reloaded but does not list the new binding; it may be reading another configuration file".into(),
                ),
                Err(why) => unverified(why),
            },
            Compositor::Sway => match sway_loaded_config() {
                Ok(text) if has_include(&text) => ShortcutState::Active,
                Ok(_) => unverified(
                    "Sway reloaded a configuration without WayExpand's include; it may have been started with another configuration file".into(),
                ),
                Err(why) => unverified(why),
            },
            Compositor::Niri => unverified(
                "niri loads a changed configuration by itself, and WayExpand cannot ask it whether it has".into(),
            ),
        }
    }

    fn reload_or_warn(&self) {
        if let Err(error) = self.reload() {
            eprintln!(
                "warning: the configuration is saved, but {} did not reload it ({error:#}); reload {} yourself",
                self.compositor.name(),
                self.compositor.name()
            );
        }
    }
}

/// The main configuration text Sway has loaded (`swaymsg -t get_config`).
fn sway_loaded_config() -> std::result::Result<String, String> {
    let output = Command::new("swaymsg")
        .args(["-r", "-t", "get_config"])
        .output()
        .map_err(|error| format!("`swaymsg -t get_config` cannot run: {error}"))?;
    if !output.status.success() {
        return Err("`swaymsg -t get_config` failed".into());
    }
    sway_config_text(&output.stdout)
}

fn sway_config_text(reply: &[u8]) -> std::result::Result<String, String> {
    serde_json::from_slice::<serde_json::Value>(reply)
        .ok()
        .and_then(|reply| reply.get("config")?.as_str().map(str::to_owned))
        .ok_or_else(|| "`swaymsg -t get_config` gave a reply WayExpand cannot read".into())
}

/// The shortcut WayExpand set: its own file, and the include that makes the
/// compositor read it.
pub(super) fn current(compositor: Compositor) -> Result<Option<Keys>> {
    let home = config_home()?;
    let main = compositor.main_config(&home);
    current_in(compositor, &main, &compositor.managed_file(&home))
}

fn current_in(compositor: Compositor, main: &Path, managed: &Path) -> Result<Option<Keys>> {
    let Some((main, _)) = read_with_mode(main)? else {
        return Ok(None);
    };
    if !has_include(&main) {
        return Ok(None);
    }
    let Some((text, _)) = read_with_mode(managed)? else {
        return Ok(None);
    };
    if !is_owned(compositor, &text) {
        return Ok(None);
    }
    Ok(shortcut_in(compositor, &text))
}

pub(super) fn set(compositor: Compositor, keys: &Keys) -> Result<ShortcutState> {
    let files = Files::locate(compositor)?;
    let runtime = |wanted: &Combo| match compositor {
        Compositor::Hyprland => hyprland_runtime_conflict(wanted),
        // A reload drops bindings added at runtime with `swaymsg bindsym`,
        // and niri has none outside its configuration.
        Compositor::Sway | Compositor::Niri => Ok(None),
    };
    let _lock = EditLock::acquire(&files.lock)?;
    set_with(&files, keys, &RealFs, &|files| files.validate(), &runtime)?;
    Ok(files.activate(keys))
}

fn set_with(
    files: &Files,
    keys: &Keys,
    fs: &dyn ConfigFs,
    validate: &dyn Fn(&Files) -> Result<()>,
    runtime: &dyn Fn(&Combo) -> ScanResult,
) -> Result<()> {
    let compositor = files.compositor;
    let (main, mode) = read_with_mode(&files.main)?
        .with_context(|| format!("{} does not exist", files.main.display()))?;
    let previous_managed = files.read_managed()?;
    match files.conflict(keys, &main, runtime) {
        Ok(None) => {}
        Ok(Some(owner)) => bail!(
            "{} is already bound in {owner}. Choose another, for example `wayexpand shortcut set Ctrl+Alt+Period`.",
            keys.display()
        ),
        Err(why) => bail!(
            "WayExpand cannot rule out that {} is already bound ({why}), so it changed nothing. Add `{}` to your {} configuration by hand if the key is free.",
            keys.display(),
            compositor.binding(keys).replace('\n', " "),
            compositor.name()
        ),
    }
    let backup = files.backup();
    let edited = add_include(&main, &compositor.include_line(&files.managed));
    if edited.is_some() {
        // A copy, not part of the edit: it is the original either way.
        fs.write(&backup, &main, mode)
            .context("cannot save a backup of the configuration; nothing was changed")?;
    }
    let mut transaction = Transaction::new(fs);
    let result = (|| -> Result<()> {
        transaction.write(
            &files.managed,
            &compositor.managed_contents(keys),
            0o644,
            previous_managed,
        )?;
        if let Some(edited) = &edited {
            transaction.write(&files.main, edited, mode, Some((main.clone(), mode)))?;
        }
        validate(files)
    })();
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(transaction.fail(error, edited.is_some().then_some(backup.as_path()))),
    }
}

pub(super) fn remove(compositor: Compositor) -> Result<()> {
    let files = Files::locate(compositor)?;
    let _lock = EditLock::acquire(&files.lock)?;
    remove_with(&files, &RealFs)?;
    files.reload_or_warn();
    Ok(())
}

fn remove_with(files: &Files, fs: &dyn ConfigFs) -> Result<()> {
    let (main, mode) = read_with_mode(&files.main)?
        .with_context(|| format!("{} does not exist", files.main.display()))?;
    let managed = files.read_managed()?;
    let edited = remove_include(&main);
    let mut transaction = Transaction::new(fs);
    let result = (|| -> Result<()> {
        if edited != main {
            transaction.write(&files.main, &edited, mode, Some((main.clone(), mode)))?;
        }
        if let Some(previous) = managed {
            transaction.remove(&files.managed, previous)?;
        }
        Ok(())
    })();
    result.map_err(|error| transaction.fail(error, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn keys(spec: &str) -> Keys {
        Keys::parse(spec).unwrap()
    }

    fn scratch(tag: u32) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("wx-shortcut-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        fs::canonicalize(directory).unwrap()
    }

    fn conflict_in(compositor: Compositor, main: &Path, spec: &str) -> ScanResult {
        let files = Files {
            compositor,
            main: main.into(),
            managed: main.with_file_name("wayexpand-shortcut.conf"),
            lock: main.with_file_name("edit.lock"),
        };
        let text = fs::read_to_string(main).unwrap();
        files.conflict(&keys(spec), &text, &|_| Ok(None))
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
                assert!(is_owned(compositor, &contents));
                assert_eq!(
                    shortcut_in(compositor, &contents),
                    Some(keys(spec)),
                    "{compositor:?} {spec}"
                );
            }
        }
    }

    fn combos(compositor: Compositor, text: &str) -> Vec<Combo> {
        let mut scan = Scan::new(compositor, None, Path::new("/nonexistent"));
        scan.file(Path::new("/nonexistent/config"), text, 0)
            .unwrap();
        scan.found
    }

    #[test]
    fn existing_bindings_are_found_through_variables_and_aliases() {
        let sway = "set $mod Mod4\nset $alt Mod1\n# bindsym Ctrl+Mod1+space exec nothing\nbindsym $mod+t exec foot\nbindsym --release Ctrl+$alt+space exec other\n";
        let found = combos(Compositor::Sway, sway);
        assert!(found.contains(&Combo::of(&keys("Super+T"))));
        assert!(found.contains(&Combo::of(&keys("Ctrl+Alt+Space"))));

        let hypr = "$mainMod = SUPER\nbind = $mainMod, period, exec, emoji\nbindl = CTRL_ALT, space, exec, other\n# bind = CTRL, k, exec, commented\n";
        let found = combos(Compositor::Hyprland, hypr);
        assert!(found.contains(&Combo::of(&keys("Super+Period"))));
        assert!(found.contains(&Combo::of(&keys("Ctrl+Alt+Space"))));
        assert!(!found.contains(&Combo::of(&keys("Ctrl+K"))));

        let niri = "input {\n    keyboard { xkb { layout \"us\"; } }\n}\nbinds {\n    Mod+T hotkey-overlay-title=\"Terminal\" { spawn \"foot\"; }\n    Ctrl+Alt+Space { spawn \"other\"; }\n    // Ctrl+K { spawn \"x\"; }\n    /* Ctrl+J { spawn \"y\"; } */\n}\n";
        let found = combos(Compositor::Niri, niri);
        // niri's Mod is Super or Alt depending on how niri runs.
        assert!(found.contains(&Combo::of(&keys("Super+T"))));
        assert!(found.contains(&Combo::of(&keys("Alt+T"))));
        assert!(found.contains(&Combo::of(&keys("Ctrl+Alt+Space"))));
        assert!(!found.contains(&Combo::of(&keys("Ctrl+K"))));
        assert!(!found.contains(&Combo::of(&keys("Ctrl+J"))));
    }

    #[test]
    fn compact_niri_binds_blocks_are_read() {
        let niri = "binds { Mod+T { spawn \"foot\"; }; Ctrl+Alt+Space { spawn \"x\"; } }\nlayout { gaps 8; }";
        let found = combos(Compositor::Niri, niri);
        assert!(found.contains(&Combo::of(&keys("Super+T"))));
        assert!(found.contains(&Combo::of(&keys("Ctrl+Alt+Space"))));
        assert_eq!(found.len(), 3, "the layout block is no binding: {found:?}");
    }

    #[test]
    fn hyprland_variables_reach_sourced_files() {
        let directory = scratch(line!());
        let main = directory.join("hyprland.conf");
        fs::write(&main, "$mainMod = SUPER\nsource = keybinds.conf\n").unwrap();
        fs::write(
            directory.join("keybinds.conf"),
            "bind = $mainMod, period, exec, other-app\n",
        )
        .unwrap();
        assert_eq!(
            conflict_in(Compositor::Hyprland, &main, "Super+Period"),
            Ok(Some(directory.join("keybinds.conf").display().to_string()))
        );
        assert_eq!(
            conflict_in(Compositor::Hyprland, &main, "Ctrl+Alt+Space"),
            Ok(None)
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn nested_and_glob_includes_are_followed() {
        let directory = scratch(line!());
        fs::create_dir_all(directory.join("config.d")).unwrap();
        let main = directory.join("config");
        fs::write(
            &main,
            format!(
                "set $mod Mod4\ninclude {}/config.d/*\n",
                directory.display()
            ),
        )
        .unwrap();
        fs::write(directory.join("config.d/10-a"), "include ../nested.conf\n").unwrap();
        fs::write(
            directory.join("config.d/20-b"),
            "bindsym $mod+Return exec foot\n",
        )
        .unwrap();
        fs::write(
            directory.join("config.d/nested.conf"),
            "bindsym Ctrl+Mod1+k exec x\n",
        )
        .unwrap();
        assert_eq!(
            conflict_in(Compositor::Sway, &main, "Ctrl+Alt+K"),
            Ok(Some(
                directory.join("config.d/nested.conf").display().to_string()
            ))
        );
        assert!(conflict_in(Compositor::Sway, &main, "Super+T")
            .unwrap()
            .is_none());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn nested_niri_includes_are_followed_and_cycles_end() {
        let directory = scratch(line!());
        let main = directory.join("config.kdl");
        fs::write(&main, "include \"a.kdl\"\n").unwrap();
        fs::write(
            directory.join("a.kdl"),
            "include \"b.kdl\"\ninclude \"config.kdl\"\n",
        )
        .unwrap();
        fs::write(
            directory.join("b.kdl"),
            "binds { Super+Period { spawn \"x\"; } }\n",
        )
        .unwrap();
        assert_eq!(
            conflict_in(Compositor::Niri, &main, "Super+Period"),
            Ok(Some(directory.join("b.kdl").display().to_string()))
        );
        assert_eq!(
            conflict_in(Compositor::Niri, &main, "Ctrl+Alt+Space"),
            Ok(None)
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn what_cannot_be_checked_is_never_taken_as_free() {
        let directory = scratch(line!());
        let main = directory.join("config");
        // A keycode binding with the same modifiers might be the same key.
        fs::write(&main, "bindcode Ctrl+Mod1+65 exec other\n").unwrap();
        assert!(conflict_in(Compositor::Sway, &main, "Ctrl+Alt+Space").is_err());
        assert!(conflict_in(Compositor::Sway, &main, "Super+Period")
            .unwrap()
            .is_none());
        // An include whose path is a variable WayExpand cannot resolve.
        fs::write(&main, "include $unknown/keys\n").unwrap();
        assert!(conflict_in(Compositor::Sway, &main, "Ctrl+Alt+Space").is_err());
        // A pattern in a directory component.
        fs::write(&main, format!("include {}/*/keys\n", directory.display())).unwrap();
        assert!(conflict_in(Compositor::Sway, &main, "Ctrl+Alt+Space").is_err());
        // Malformed niri syntax.
        let kdl = directory.join("config.kdl");
        fs::write(&kdl, "binds {\n    Ctrl+Alt+K { spawn \"x\"; }\n").unwrap();
        assert!(conflict_in(Compositor::Niri, &kdl, "Ctrl+Alt+Space").is_err());
        // An included file that cannot be read.
        let locked = directory.join("locked.conf");
        fs::write(&locked, "bindsym Ctrl+Mod1+space exec x\n").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_to_string(&locked).is_err() {
            fs::write(&main, "include locked.conf\n").unwrap();
            assert!(conflict_in(Compositor::Sway, &main, "Ctrl+Alt+Space").is_err());
        }
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).unwrap();
        // A missing include binds nothing.
        fs::write(&main, "include missing.conf\n").unwrap();
        assert_eq!(
            conflict_in(Compositor::Sway, &main, "Ctrl+Alt+Space"),
            Ok(None)
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn hyprlands_loaded_bindings_are_checked() {
        let wanted = Combo::of(&keys("Super+Period"));
        let binds = serde_json::json!([
            {"modmask": 64, "key": "period", "keycode": 0, "dispatcher": "exec", "arg": "other"},
        ]);
        assert!(hyprland_loaded_binding(&wanted, &binds).unwrap().is_some());
        // WayExpand's own binding is no conflict.
        let ours = serde_json::json!([
            {"modmask": 64, "key": "period", "keycode": 0, "dispatcher": "exec", "arg": PICKER_COMMAND},
        ]);
        assert_eq!(hyprland_loaded_binding(&wanted, &ours), Ok(None));
        // Other modifiers are other combinations; a keycode cannot be compared.
        let other = serde_json::json!([
            {"modmask": 65, "key": "period", "keycode": 0},
            {"modmask": 64, "key": "", "keycode": 60},
        ]);
        assert!(hyprland_loaded_binding(&wanted, &other).is_err());
        let other = serde_json::json!([{"modmask": 65, "key": "period", "keycode": 0}]);
        assert_eq!(hyprland_loaded_binding(&wanted, &other), Ok(None));
        // A reply that is not a list of bindings rules nothing out.
        assert!(hyprland_loaded_binding(&wanted, &serde_json::json!({"error": "x"})).is_err());
    }

    fn exited(code: i32, stdout: &str, stderr: &str) -> std::io::Result<std::process::Output> {
        use std::os::unix::process::ExitStatusExt;
        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        })
    }

    #[test]
    fn a_hyprland_that_cannot_be_asked_never_counts_as_free() {
        let wanted = Combo::of(&keys("Ctrl+Alt+Space"));
        let check = |output| {
            hyprland_binds_from(output).and_then(|binds| hyprland_loaded_binding(&wanted, &binds))
        };
        // hyprctl missing, failing, or replying with something unreadable.
        assert!(check(Err(std::io::Error::from(std::io::ErrorKind::NotFound))).is_err());
        assert!(check(exited(1, "", "HYPRLAND_INSTANCE_SIGNATURE was not set")).is_err());
        assert!(check(exited(0, "not json", "")).is_err());
        assert!(check(exited(0, "", "")).is_err());
        // A readable reply without the combination is free.
        assert_eq!(check(exited(0, "[]", "")), Ok(None));
        // A binding added at runtime (`hyprctl keyword bind`) is in the reply.
        let taken = r#"[{"modmask": 12, "key": "space", "keycode": 0, "dispatcher": "exec", "arg": "rofi"}]"#;
        assert!(check(exited(0, taken, "")).unwrap().is_some());
    }

    #[test]
    fn activation_is_confirmed_only_by_the_running_compositor() {
        let wanted = Combo::of(&keys("Ctrl+Alt+Space"));
        let ours = |modmask: u64, key: &str| serde_json::json!([{"modmask": modmask, "key": key, "keycode": 0, "dispatcher": "exec", "arg": PICKER_COMMAND}]);
        assert!(hyprland_has_picker_binding(&wanted, &ours(12, "space")));
        assert!(hyprland_has_picker_binding(&wanted, &ours(12, "SPACE")));
        assert!(!hyprland_has_picker_binding(&wanted, &ours(76, "space")));
        assert!(!hyprland_has_picker_binding(&wanted, &ours(12, "period")));
        assert!(!hyprland_has_picker_binding(
            &wanted,
            &serde_json::json!([])
        ));

        let include = Compositor::Sway
            .include_line(Path::new("/home/u/.config/sway/wayexpand-shortcut.conf"));
        let loaded =
            serde_json::json!({"config": format!("set $mod Mod4\n{include}\n")}).to_string();
        assert!(has_include(&sway_config_text(loaded.as_bytes()).unwrap()));
        // A Sway started with `-c` on another file loaded no include.
        let other = serde_json::json!({"config": "set $mod Mod4\n"}).to_string();
        assert!(!has_include(&sway_config_text(other.as_bytes()).unwrap()));
        assert!(sway_config_text(b"{}").is_err());
    }

    #[test]
    fn sway_includes_separated_by_tabs_are_followed() {
        let directory = scratch(line!());
        let main = directory.join("config");
        fs::write(
            directory.join("keys"),
            "bindsym Ctrl+Mod1+space exec rofi\n",
        )
        .unwrap();
        fs::write(&main, "include\tkeys\n").unwrap();
        assert!(conflict_in(Compositor::Sway, &main, "Ctrl+Alt+Space")
            .unwrap()
            .is_some());
        // `includes` is another word, not an include.
        fs::write(&main, "includes keys\n").unwrap();
        assert_eq!(
            conflict_in(Compositor::Sway, &main, "Ctrl+Alt+Space"),
            Ok(None)
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn only_one_shortcut_edit_runs_at_a_time() {
        let directory = scratch(line!());
        let lock = directory.join("edit.lock");
        let held = EditLock::acquire(&lock).unwrap();
        let error = EditLock::acquire(&lock)
            .err()
            .expect("a second edit is refused");
        assert!(format!("{error:#}").contains("in progress"));
        drop(held);
        EditLock::acquire(&lock).unwrap();
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn dropping_the_edit_lock_releases_it_while_a_copy_of_its_descriptor_is_open() {
        // A process spawned while the lock is held shares its open file
        // description until it execs. Model that copy with dup.
        let directory = scratch(line!());
        let lock = directory.join("edit.lock");
        let held = EditLock::acquire(&lock).unwrap();
        let inherited = held.0.try_clone().unwrap();
        drop(held);
        let again = EditLock::acquire(&lock)
            .expect("the lock is released although a copy of its descriptor is still open");
        drop(again);
        drop(inherited);
        fs::remove_dir_all(&directory).unwrap();
    }

    /// Real file operations, except that another program edits `path` just
    /// before WayExpand's first write.
    struct InterveningEdit<'a> {
        path: &'a Path,
        edit: &'a str,
        done: Cell<bool>,
    }

    impl ConfigFs for InterveningEdit<'_> {
        fn write(&self, path: &Path, contents: &str, mode: u32) -> Result<()> {
            if !self.done.replace(true) {
                fs::write(self.path, self.edit).unwrap();
            }
            RealFs.write(path, contents, mode)
        }

        fn remove(&self, path: &Path) -> Result<()> {
            RealFs.remove(path)
        }
    }

    #[test]
    fn an_edit_made_by_another_program_meanwhile_is_never_overwritten() {
        let setup = hyprland_setup(line!());
        let files = &setup.files;
        let theirs = "$mainMod = SUPER\nbind = $mainMod, period, exec, emoji\nbind = SUPER, k, exec, kitty\n";
        // The user saves the main configuration after WayExpand read it.
        let fs_ = InterveningEdit {
            path: &files.main,
            edit: theirs,
            done: Cell::new(false),
        };
        let error =
            set_with(files, &keys("Ctrl+Alt+Space"), &fs_, &valid, &no_runtime).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("changed while WayExpand was editing it"),
            "{message}"
        );
        assert!(
            message.contains("the previous configuration was restored"),
            "{message}"
        );
        assert_eq!(fs::read_to_string(&files.main).unwrap(), theirs);
        assert!(!files.managed.exists());
        fs::remove_dir_all(&setup.directory).unwrap();
    }

    #[test]
    fn a_rollback_never_reverts_an_edit_made_after_wayexpand_wrote() {
        let setup = hyprland_setup(line!());
        let files = &setup.files;
        let theirs = "# edited by hand after WayExpand wrote\n";
        // Validation fails after the user has already edited the main file.
        let error = set_with(
            files,
            &keys("Ctrl+Alt+Space"),
            &RealFs,
            &|files| {
                fs::write(&files.main, theirs).unwrap();
                bail!("validator rejected it")
            },
            &no_runtime,
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("left it as it is"), "{message}");
        assert!(!message.contains("was restored"), "{message}");
        assert!(message.contains(&files.backup().display().to_string()));
        assert_eq!(fs::read_to_string(&files.main).unwrap(), theirs);
        // WayExpand's own file, untouched by anyone else, was rolled back.
        assert!(!files.managed.exists());
        fs::remove_dir_all(&setup.directory).unwrap();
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

    /// Real file operations, except that operation number `fail_at` fails
    /// (and, with `rollback_fails`, every one after it).
    struct FaultyFs {
        operations: Cell<usize>,
        fail_at: usize,
        rollback_fails: bool,
    }

    impl FaultyFs {
        fn new(fail_at: usize, rollback_fails: bool) -> Self {
            FaultyFs {
                operations: Cell::new(0),
                fail_at,
                rollback_fails,
            }
        }

        fn step(&self) -> Result<()> {
            let index = self.operations.get();
            self.operations.set(index + 1);
            if index == self.fail_at || (self.rollback_fails && index > self.fail_at) {
                bail!("injected failure (no space left on device)");
            }
            Ok(())
        }
    }

    impl ConfigFs for FaultyFs {
        fn write(&self, path: &Path, contents: &str, mode: u32) -> Result<()> {
            self.step()?;
            RealFs.write(path, contents, mode)
        }

        fn remove(&self, path: &Path) -> Result<()> {
            self.step()?;
            RealFs.remove(path)
        }
    }

    struct Setup {
        directory: PathBuf,
        files: Files,
        original: &'static str,
    }

    fn hyprland_setup(tag: u32) -> Setup {
        let directory = scratch(tag);
        let main = directory.join("hyprland.conf");
        let original = "$mainMod = SUPER\nbind = $mainMod, period, exec, emoji\n";
        fs::write(&main, original).unwrap();
        fs::set_permissions(&main, fs::Permissions::from_mode(0o600)).unwrap();
        Setup {
            files: Files {
                compositor: Compositor::Hyprland,
                main,
                managed: directory.join("wayexpand-shortcut.conf"),
                lock: directory.join("edit.lock"),
            },
            directory,
            original,
        }
    }

    fn no_runtime(_: &Combo) -> ScanResult {
        Ok(None)
    }

    fn valid(_: &Files) -> Result<()> {
        Ok(())
    }

    #[test]
    fn set_and_remove_edit_only_wayexpands_lines_and_refuse_conflicts() {
        let setup = hyprland_setup(line!());
        let files = &setup.files;
        let taken = set_with(files, &keys("Super+Period"), &RealFs, &valid, &no_runtime);
        assert!(format!("{:#}", taken.unwrap_err()).contains("already bound"));
        assert!(!files.managed.exists());

        set_with(files, &keys("Ctrl+Alt+Space"), &RealFs, &valid, &no_runtime).unwrap();
        let main = fs::read_to_string(&files.main).unwrap();
        assert!(main.starts_with(setup.original) && has_include(&main));
        assert_eq!(
            fs::metadata(&files.main).unwrap().permissions().mode() & 0o777,
            0o600,
            "permissions are kept"
        );
        assert_eq!(fs::read_to_string(files.backup()).unwrap(), setup.original);
        assert_eq!(
            current_in(Compositor::Hyprland, &files.main, &files.managed).unwrap(),
            Some(keys("Ctrl+Alt+Space"))
        );
        // WayExpand's own file is no conflict for a later `set`.
        set_with(files, &keys("Ctrl+Alt+Space"), &RealFs, &valid, &no_runtime).unwrap();

        remove_with(files, &RealFs).unwrap();
        assert_eq!(fs::read_to_string(&files.main).unwrap(), setup.original);
        assert!(!files.managed.exists());
        fs::remove_dir_all(&setup.directory).unwrap();
    }

    #[test]
    fn current_needs_the_include_as_well_as_the_file() {
        let setup = hyprland_setup(line!());
        let files = &setup.files;
        fs::write(
            &files.managed,
            Compositor::Hyprland.managed_contents(&keys("Ctrl+Alt+Space")),
        )
        .unwrap();
        // The file is there, but the main configuration does not read it.
        assert_eq!(
            current_in(Compositor::Hyprland, &files.main, &files.managed).unwrap(),
            None
        );
        fs::remove_dir_all(&setup.directory).unwrap();
    }

    #[test]
    fn a_file_wayexpand_did_not_write_is_never_overwritten_or_removed() {
        let setup = hyprland_setup(line!());
        let files = &setup.files;
        let foreign = "bind = SUPER, k, exec, mine\n";
        fs::write(&files.managed, foreign).unwrap();
        assert!(set_with(files, &keys("Ctrl+Alt+Space"), &RealFs, &valid, &no_runtime).is_err());
        assert!(remove_with(files, &RealFs).is_err());
        assert_eq!(fs::read_to_string(&files.managed).unwrap(), foreign);
        assert_eq!(fs::read_to_string(&files.main).unwrap(), setup.original);
        assert_eq!(
            current_in(Compositor::Hyprland, &files.main, &files.managed).unwrap(),
            None
        );
        fs::remove_dir_all(&setup.directory).unwrap();
    }

    #[test]
    fn any_failed_step_restores_every_file_and_says_so() {
        // Operations of a first `set`: backup, managed file, main file.
        for fail_at in 0..3 {
            let setup = hyprland_setup(line!() * 10 + fail_at as u32);
            let files = &setup.files;
            let error = set_with(
                files,
                &keys("Ctrl+Alt+Space"),
                &FaultyFs::new(fail_at, false),
                &valid,
                &no_runtime,
            )
            .unwrap_err();
            let message = format!("{error:#}");
            assert!(
                message.contains("nothing was changed")
                    || message.contains("the previous configuration was restored"),
                "step {fail_at}: {message}"
            );
            assert_eq!(fs::read_to_string(&files.main).unwrap(), setup.original);
            assert!(!files.managed.exists(), "step {fail_at}");
            fs::remove_dir_all(&setup.directory).unwrap();
        }
        // A failed validation is undone the same way.
        let setup = hyprland_setup(line!());
        let error = set_with(
            &setup.files,
            &keys("Ctrl+Alt+Space"),
            &RealFs,
            &|_| bail!("validator rejected it"),
            &no_runtime,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("the previous configuration was restored"));
        assert_eq!(
            fs::read_to_string(&setup.files.main).unwrap(),
            setup.original
        );
        assert!(!setup.files.managed.exists());
        fs::remove_dir_all(&setup.directory).unwrap();
    }

    #[test]
    fn a_failed_restore_is_reported_with_the_backup() {
        let setup = hyprland_setup(line!());
        let files = &setup.files;
        // The main file write succeeds; validation fails; every restore fails.
        let error = set_with(
            files,
            &keys("Ctrl+Alt+Space"),
            &FaultyFs::new(3, true),
            &|_| bail!("validator rejected it"),
            &no_runtime,
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("restoring the previous configuration also failed"));
        assert!(message.contains(&files.backup().display().to_string()));
        assert!(!message.contains("was restored"));
        assert_eq!(fs::read_to_string(files.backup()).unwrap(), setup.original);
        fs::remove_dir_all(&setup.directory).unwrap();
    }

    #[test]
    fn a_failed_remove_step_restores_the_include() {
        let setup = hyprland_setup(line!());
        let files = &setup.files;
        set_with(files, &keys("Ctrl+Alt+Space"), &RealFs, &valid, &no_runtime).unwrap();
        let edited = fs::read_to_string(&files.main).unwrap();
        // Operations of `remove`: main file, then the managed file.
        let error = remove_with(files, &FaultyFs::new(1, false)).unwrap_err();
        assert!(format!("{error:#}").contains("the previous configuration was restored"));
        assert_eq!(fs::read_to_string(&files.main).unwrap(), edited);
        assert!(files.managed.exists());
        fs::remove_dir_all(&setup.directory).unwrap();
    }
}
