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
            }
        }
        if invalid > 0 {
            println!("{invalid} package(s) with an unreadable manifest were skipped.");
        }
    }
    Ok(matches
        .into_iter()
        .map(|summary| {
            serde_json::json!({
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
