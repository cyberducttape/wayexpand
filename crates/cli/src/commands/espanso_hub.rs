//! `espanso:<package>` references: packages from a registered offline copy of
//! the Espanso Hub, converted to ordinary unsigned packs on demand so that
//! `pack inspect` and `pack install` apply every pack check to them.

use crate::{errors::config_error, *};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const REFERENCE_PREFIX: &str = "espanso:";

/// A parsed `espanso:[<library>/]<package>[@<version>]` reference.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HubReference<'a> {
    pub library: Option<&'a str>,
    pub package: &'a str,
    pub version: Option<&'a str>,
}

pub(crate) fn parse_reference(text: &str) -> Option<Result<HubReference<'_>>> {
    let rest = text.strip_prefix(REFERENCE_PREFIX)?;
    let (rest, version) = match rest.split_once('@') {
        Some((rest, version)) => (rest, Some(version)),
        None => (rest, None),
    };
    let (library, package) = match rest.split_once('/') {
        Some((library, package)) => (Some(library), package),
        None => (None, rest),
    };
    if library.is_some_and(|library| !wayexpand_core::is_valid_pack_id(library))
        || !wayexpand_core::is_valid_espanso_hub_name(package)
        || version.is_some_and(|version| semver::Version::parse(version).is_err())
    {
        return Some(Err(usage_error(
            "use `espanso:<package>`, `espanso:<package>@<version>` or `espanso:<library>/<package>`",
        )));
    }
    Some(Ok(HubReference {
        library,
        package,
        version,
    }))
}

/// Registered libraries that hold an Espanso Hub copy.
pub(crate) fn registered_hubs() -> Result<Vec<(String, PathBuf)>> {
    Ok(super::library::registered_library_paths()?
        .into_iter()
        .filter(|(_, path)| wayexpand_core::is_espanso_hub(path))
        .collect())
}

/// A hub package converted into a private temporary pack directory, which is
/// removed when this is dropped.
pub(crate) struct ConvertedHubPack {
    pub directory: PathBuf,
    pub library: String,
    pub conversion: wayexpand_core::EspansoHubConversion,
}

impl Drop for ConvertedHubPack {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

pub(crate) fn convert_reference(reference: &HubReference<'_>) -> Result<ConvertedHubPack> {
    let hubs = registered_hubs()?;
    if hubs.is_empty() {
        bail!(
            "no Espanso Hub copy is registered; add one with `wayexpand library add https://github.com/espanso/hub --name espanso-hub`"
        );
    }
    let candidates: Vec<_> = hubs
        .into_iter()
        .filter(|(name, _)| reference.library.is_none_or(|library| library == name))
        .collect();
    let mut found = Vec::new();
    let mut last_error = None;
    for (name, path) in candidates {
        match wayexpand_core::find_espanso_hub_package(&path, reference.package, reference.version)
        {
            Ok(package) => found.push((name, package)),
            Err(error) => last_error = Some(error),
        }
    }
    let (library, package) = match found.len() {
        1 => found.remove(0),
        0 => match (reference.library, last_error) {
            (Some(library), None) => bail!("no registered Espanso Hub copy is named {library}"),
            (_, Some(error)) => return Err(config_error(error.to_string())),
            (None, None) => unreachable!("at least one hub is registered"),
        },
        _ => bail!(
            "more than one registered Espanso Hub copy has {}; use espanso:<library>/{}",
            reference.package,
            reference.package
        ),
    };
    let directory = private_conversion_directory()?;
    // Construct the guard first so the directory is removed on every path.
    let mut cleanup = CleanupDirectory(Some(directory.clone()));
    let conversion =
        wayexpand_core::convert_espanso_hub_package(&package, &directory).map_err(|error| {
            config_error(format!(
                "Espanso Hub package {} {} cannot be used: {error}",
                package.name, package.version
            ))
        })?;
    cleanup.disarm();
    Ok(ConvertedHubPack {
        directory,
        library,
        conversion,
    })
}

/// Removes a directory when dropped, unless disarmed once its ownership has
/// passed elsewhere.
struct CleanupDirectory(Option<PathBuf>);

impl CleanupDirectory {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for CleanupDirectory {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// A fresh mode-0700 directory inside the private library root. Its name
/// starts with a dot, which is never a valid library name, so listings skip
/// it.
fn private_conversion_directory() -> Result<PathBuf> {
    let root = super::library::library_root()?;
    super::config::prepare_private_directory(&root)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let directory = root.join(format!(".espanso-{}-{nonce}", std::process::id()));
    fs::create_dir(&directory).map_err(|error| {
        config_error(format!(
            "could not create a private conversion directory: {error}"
        ))
    })?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).map_err(|error| {
        let _ = fs::remove_dir_all(&directory);
        config_error(format!(
            "could not secure the conversion directory: {error}"
        ))
    })?;
    Ok(directory)
}

/// Tell the user what the conversion left out. Matches are named by trigger
/// only; snippet text is never printed.
pub(crate) fn print_conversion_summary(converted: &ConvertedHubPack) {
    let conversion = &converted.conversion;
    eprintln!(
        "Converted Espanso Hub package {} {} from {}: {} match(es) kept, {} left out. Hub packages are unreviewed.",
        conversion.package.name,
        conversion.package.version,
        converted.library,
        conversion.inspection.expansion_count,
        conversion.report.unsupported,
    );
    const SHOWN: usize = 10;
    for unsupported in conversion.report.unsupported_matches.iter().take(SHOWN) {
        eprintln!(
            "  left out {}: {}",
            printable(&unsupported.trigger),
            unsupported.reason
        );
    }
    if conversion.report.unsupported_matches.len() > SHOWN {
        eprintln!(
            "  … and {} more",
            conversion.report.unsupported_matches.len() - SHOWN
        );
    }
}

pub(crate) fn conversion_json(converted: &ConvertedHubPack) -> serde_json::Value {
    let conversion = &converted.conversion;
    serde_json::json!({
        "library": converted.library,
        "package": conversion.package.name,
        "version": conversion.package.version,
        "kept": conversion.inspection.expansion_count,
        "left_out": conversion.report.unsupported,
        "left_out_matches": conversion.report.unsupported_matches,
    })
}

/// Triggers come from untrusted YAML; show control characters escaped.
fn printable(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

fn summary_matches(summary: &wayexpand_core::EspansoHubSummary, query: &str) -> bool {
    query.is_empty()
        || summary.name.to_lowercase().contains(query)
        || summary.title.to_lowercase().contains(query)
        || summary.description.to_lowercase().contains(query)
        || summary
            .tags
            .iter()
            .any(|tag| tag.to_lowercase().contains(query))
}

/// How a hub package converts, cached per hub copy so that search can show
/// it. Reasons are fixed categories, never hub-supplied text.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct HubCompatibility {
    pub version: String,
    pub convertible: bool,
    pub kept: usize,
    pub left_out: usize,
    /// The most common reasons matches were left out, most frequent first.
    pub reasons: Vec<ReasonCount>,
    /// Why the package cannot be converted at all, when it cannot.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ReasonCount {
    pub reason: String,
    pub count: usize,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CompatibilityIndex {
    format: u32,
    /// The hub copy's commit and the converter's build: a change to either
    /// recomputes the index.
    revision: String,
    converter: String,
    packages: std::collections::BTreeMap<String, HubCompatibility>,
}

const COMPATIBILITY_INDEX_FILE: &str = ".wayexpand-hub-compatibility.json";
const COMPATIBILITY_INDEX_FORMAT: u32 = 1;
const MAX_COMPATIBILITY_INDEX_BYTES: u64 = 4 * 1024 * 1024;
const SHOWN_REASONS: usize = 3;

/// A fixed category for a left-out match's reason.
fn reason_category(reason: &str) -> &'static str {
    let has = |needle: &str| reason.contains(needle);
    if has("executes external code") {
        "runs scripts or shell commands"
    } else if has("clipboard") {
        "reads the clipboard"
    } else if has("form") {
        "uses a form WayExpand cannot convert"
    } else if has("nested match") {
        "uses nested matches"
    } else if has("defined more than once") {
        "defines a trigger more than once"
    } else if has("template syntax") {
        "uses template syntax WayExpand cannot parse"
    } else if has("no safe automatic conversion") {
        "uses an unsupported variable type"
    } else if has("date variable") {
        "uses date options WayExpand cannot convert"
    } else if has("choice variable") || has("random variable") {
        "uses choice or random lists that need manual conversion"
    } else if has("option") || has("parameters") {
        "uses options WayExpand does not map"
    } else if has("no `trigger`") {
        "has no trigger"
    } else {
        "uses another unsupported feature"
    }
}

fn top_reasons<'a>(reasons: impl IntoIterator<Item = &'a str>) -> Vec<ReasonCount> {
    let mut counts: std::collections::BTreeMap<&'static str, usize> = Default::default();
    for reason in reasons {
        *counts.entry(reason_category(reason)).or_default() += 1;
    }
    let mut counts: Vec<_> = counts.into_iter().collect();
    counts.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(right.0)));
    counts
        .into_iter()
        .take(SHOWN_REASONS)
        .map(|(reason, count)| ReasonCount {
            reason: reason.to_owned(),
            count,
        })
        .collect()
}

fn problem_category(error: &wayexpand_core::EspansoHubError) -> &'static str {
    use wayexpand_core::EspansoHubError as E;
    match error {
        E::NothingConverted { .. } => "no match converts safely",
        E::TooLarge { .. } => "a package file exceeds the size limit",
        E::Manifest(_) => "its manifest is invalid",
        E::Import(_) => "its match file cannot be imported",
        E::Pack(_) => "the converted pack exceeds pack limits",
        E::Read { .. } | E::NotRegular { .. } => "a package file cannot be read",
        _ => "it cannot be converted",
    }
}

/// Convert one package into a private temporary directory, only to learn
/// how it converts.
fn assess_package(package: &wayexpand_core::EspansoHubPackage) -> Result<HubCompatibility> {
    let directory = private_conversion_directory()?;
    let result = wayexpand_core::convert_espanso_hub_package(package, &directory);
    let _ = fs::remove_dir_all(&directory);
    Ok(match result {
        Ok(conversion) => HubCompatibility {
            version: package.version.clone(),
            convertible: true,
            kept: conversion.inspection.expansion_count,
            left_out: conversion.report.unsupported,
            reasons: top_reasons(
                conversion
                    .report
                    .unsupported_matches
                    .iter()
                    .map(|unsupported| unsupported.reason.as_str()),
            ),
            problem: None,
        },
        Err(error) => {
            let (left_out, reasons) = match &error {
                wayexpand_core::EspansoHubError::NothingConverted {
                    unsupported,
                    reasons,
                } => (
                    *unsupported,
                    top_reasons(reasons.iter().map(String::as_str)),
                ),
                _ => (0, Vec::new()),
            };
            HubCompatibility {
                version: package.version.clone(),
                convertible: false,
                kept: 0,
                left_out,
                reasons,
                problem: Some(problem_category(&error).to_owned()),
            }
        }
    })
}

fn read_compatibility_index(path: &Path, revision: &str) -> Option<CompatibilityIndex> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.join(COMPATIBILITY_INDEX_FILE))
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_COMPATIBILITY_INDEX_BYTES {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_COMPATIBILITY_INDEX_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    let index: CompatibilityIndex = serde_json::from_str(&text).ok()?;
    (index.format == COMPATIBILITY_INDEX_FORMAT
        && index.revision == revision
        && index.converter == build_info::COMMIT)
        .then_some(index)
}

/// The compatibility of every package in a hub copy: read from the cache
/// when it is for this commit and this build, otherwise computed (once, by
/// converting each package) and cached. Packages that cannot be listed are
/// left out of the map.
pub(crate) fn compatibility_index(
    path: &Path,
) -> Result<std::collections::BTreeMap<String, HubCompatibility>> {
    let revision = crate::sync::git_library_ok(path, &["rev-parse", "HEAD"])?;
    if let Some(index) = read_compatibility_index(path, &revision) {
        return Ok(index.packages);
    }
    let (summaries, _) = wayexpand_core::list_espanso_hub(path)
        .map_err(|error| config_error(format!("Espanso Hub copy: {error}")))?;
    eprintln!(
        "Checking how {} Espanso Hub package(s) convert; this happens once per hub copy…",
        summaries.len()
    );
    let mut packages = std::collections::BTreeMap::new();
    for summary in summaries {
        if let Ok(package) =
            wayexpand_core::find_espanso_hub_package(path, &summary.name, Some(&summary.version))
        {
            packages.insert(summary.name, assess_package(&package)?);
        }
    }
    let index = CompatibilityIndex {
        format: COMPATIBILITY_INDEX_FORMAT,
        revision,
        converter: build_info::COMMIT.to_owned(),
        packages,
    };
    // Written beside the checkout's files and renamed into place, so a
    // reader never sees a partial index. A failed write only costs a
    // recomputation next time.
    let temporary = path.join(format!(
        "{COMPATIBILITY_INDEX_FILE}.{}.tmp",
        std::process::id()
    ));
    let written = serde_json::to_vec(&index)
        .map_err(std::io::Error::other)
        .and_then(|bytes| {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&temporary)?;
            std::io::Write::write_all(&mut file, &bytes)?;
            file.sync_all()?;
            fs::rename(&temporary, path.join(COMPATIBILITY_INDEX_FILE))
        });
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    Ok(index.packages)
}

/// One line for search results.
fn compatibility_line(compatibility: &HubCompatibility) -> String {
    let reasons = compatibility
        .reasons
        .iter()
        .map(|reason| format!("{} ({})", reason.reason, reason.count))
        .collect::<Vec<_>>()
        .join("; ");
    match (&compatibility.problem, compatibility.left_out) {
        (Some(problem), _) if reasons.is_empty() => format!("Cannot be converted: {problem}"),
        (Some(problem), _) => format!("Cannot be converted: {problem}; left out: {reasons}"),
        (None, 0) => format!("Converts fully: {} snippet(s)", compatibility.kept),
        (None, left_out) => format!(
            "Converts {} of {} snippet(s); left out: {reasons}",
            compatibility.kept,
            compatibility.kept + left_out
        ),
    }
}

/// Search one hub copy. Returns the JSON entries; prints them unless `json`.
pub(crate) fn search_hub(
    library: &str,
    path: &Path,
    query: &str,
    json: bool,
) -> Result<Vec<serde_json::Value>> {
    let (summaries, invalid) = wayexpand_core::list_espanso_hub(path)
        .map_err(|error| config_error(format!("Espanso Hub copy {library}: {error}")))?;
    let query = query.trim().to_lowercase();
    let matches: Vec<_> = summaries
        .into_iter()
        .filter(|summary| summary_matches(summary, &query))
        .collect();
    // Compatibility is informational: a failure to compute it never hides
    // search results.
    let compatibility = if matches.is_empty() {
        Default::default()
    } else {
        compatibility_index(path).unwrap_or_default()
    };
    let compatibility_of = |summary: &wayexpand_core::EspansoHubSummary| {
        compatibility
            .get(&summary.name)
            .filter(|entry| entry.version == summary.version)
    };
    if !json {
        if matches.is_empty() {
            println!("No matching Espanso Hub packages in {library}.");
        } else {
            println!(
                "{} Espanso Hub package(s) in {library} (unreviewed; converted on install, nothing is run):",
                matches.len()
            );
            for summary in &matches {
                println!(
                    "espanso:{} {} — {}{}",
                    summary.name,
                    summary.version,
                    summary.title,
                    summary
                        .author
                        .as_deref()
                        .map(|author| format!(" by {author}"))
                        .unwrap_or_default()
                );
                if !summary.description.is_empty() {
                    println!("  {}", summary.description);
                }
                if let Some(entry) = compatibility_of(summary) {
                    println!("  {}", compatibility_line(entry));
                }
            }
        }
        if invalid > 0 {
            println!("{invalid} package(s) with an unreadable manifest were skipped.");
        }
    }
    Ok(matches
        .into_iter()
        .map(|summary| {
            let compatibility = compatibility_of(&summary).cloned();
            serde_json::json!({
                "compatibility": compatibility,
                "reference": format!("{REFERENCE_PREFIX}{}", summary.name),
                "library": library,
                "package": summary.name,
                "version": summary.version,
                "title": summary.title,
                "description": summary.description,
                "author": summary.author,
                "tags": summary.tags,
                "review": serde_json::Value::Null,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_out_reasons_become_fixed_categories() {
        assert_eq!(
            reason_category("shell variable `out` executes external code and was not imported"),
            "runs scripts or shell commands"
        );
        assert_eq!(
            reason_category(
                "the trigger is defined more than once, so neither definition was imported"
            ),
            "defines a trigger more than once"
        );
        // Hub-supplied names never reach the category.
        assert_eq!(
            reason_category(
                "strict mode discarded the match because option `\u{1b}[31m` is not mapped"
            ),
            "uses options WayExpand does not map"
        );
        assert_eq!(
            reason_category("something new"),
            "uses another unsupported feature"
        );
        let reasons = top_reasons([
            "clipboard variable `c` was not imported",
            "shell variable `a` executes external code and was not imported",
            "script variable `b` executes external code and was not imported",
            "match has no `trigger` or `triggers` value",
            "nested match references \":x\", which was not imported as a static snippet",
        ]);
        assert_eq!(reasons.len(), SHOWN_REASONS);
        assert_eq!(reasons[0].reason, "runs scripts or shell commands");
        assert_eq!(reasons[0].count, 2);
    }

    #[test]
    fn compatibility_lines_say_what_converts() {
        let mut entry = HubCompatibility {
            version: "1.0.0".into(),
            convertible: true,
            kept: 48,
            left_out: 0,
            reasons: Vec::new(),
            problem: None,
        };
        assert_eq!(compatibility_line(&entry), "Converts fully: 48 snippet(s)");
        entry.left_out = 2;
        entry.reasons = vec![ReasonCount {
            reason: "reads the clipboard".into(),
            count: 2,
        }];
        assert_eq!(
            compatibility_line(&entry),
            "Converts 48 of 50 snippet(s); left out: reads the clipboard (2)"
        );
        entry.convertible = false;
        entry.kept = 0;
        entry.problem = Some("no match converts safely".into());
        assert_eq!(
            compatibility_line(&entry),
            "Cannot be converted: no match converts safely; left out: reads the clipboard (2)"
        );
    }

    #[test]
    fn a_stale_or_foreign_compatibility_index_is_ignored() {
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-hub-index-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        let write = |format: u32, revision: &str, converter: &str| {
            let index = CompatibilityIndex {
                format,
                revision: revision.into(),
                converter: converter.into(),
                packages: Default::default(),
            };
            fs::write(
                directory.join(COMPATIBILITY_INDEX_FILE),
                serde_json::to_vec(&index).unwrap(),
            )
            .unwrap();
        };
        write(COMPATIBILITY_INDEX_FORMAT, "abc", build_info::COMMIT);
        assert!(read_compatibility_index(&directory, "abc").is_some());
        assert!(read_compatibility_index(&directory, "def").is_none());
        write(COMPATIBILITY_INDEX_FORMAT, "abc", "another-build");
        assert!(read_compatibility_index(&directory, "abc").is_none());
        write(COMPATIBILITY_INDEX_FORMAT + 1, "abc", build_info::COMMIT);
        assert!(read_compatibility_index(&directory, "abc").is_none());
        // A symlinked index is never followed.
        write(COMPATIBILITY_INDEX_FORMAT, "abc", build_info::COMMIT);
        fs::rename(
            directory.join(COMPATIBILITY_INDEX_FILE),
            directory.join("real.json"),
        )
        .unwrap();
        std::os::unix::fs::symlink("real.json", directory.join(COMPATIBILITY_INDEX_FILE)).unwrap();
        assert!(read_compatibility_index(&directory, "abc").is_none());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn references_parse_strictly() {
        assert_eq!(
            parse_reference("espanso:greetings").unwrap().unwrap(),
            HubReference {
                library: None,
                package: "greetings",
                version: None
            }
        );
        assert_eq!(
            parse_reference("espanso:hub/greetings@1.2.3")
                .unwrap()
                .unwrap(),
            HubReference {
                library: Some("hub"),
                package: "greetings",
                version: Some("1.2.3")
            }
        );
        assert!(parse_reference("greetings").is_none());
        for bad in [
            "espanso:",
            "espanso:../etc",
            "espanso:Greetings",
            "espanso:a/b/c",
            "espanso:greetings@latest",
            "espanso:/greetings",
        ] {
            assert!(parse_reference(bad).unwrap().is_err(), "{bad}");
        }
    }

    #[test]
    fn printable_escapes_control_characters() {
        assert_eq!(printable(":x\u{1b}[31m"), ":x\\u{1b}[31m");
    }
}
