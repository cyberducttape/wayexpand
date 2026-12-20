//! Converts packages from an offline copy of the Espanso Hub
//! (`packages/<name>/<version>/{_manifest.yml,package.yml}`) into ordinary,
//! unsigned WayExpand packs.
//!
//! The hub is untrusted input. Only `_manifest.yml` and `package.yml` are
//! read, both with a byte limit and without following symlinks; the matches go
//! through the strict Espanso importer, which drops anything it cannot convert
//! exactly (shell and script variables among them) instead of guessing. The
//! result is then inspected like any other pack, so installation keeps every
//! pack trust, policy and fingerprint check.

use crate::{
    inspect_pack, EspansoImportReport, ExpansionConfig, MigrationError, PackError, PackInspection,
    PackManifest,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
use thiserror::Error;

/// Directory of a hub checkout that holds the packages.
pub const ESPANSO_HUB_PACKAGES_DIR: &str = "packages";
/// Per-package metadata file.
pub const ESPANSO_HUB_MANIFEST_FILE: &str = "_manifest.yml";
/// Per-package match file.
pub const ESPANSO_HUB_PACKAGE_FILE: &str = "package.yml";
/// Pack-id prefix for converted packages, so they cannot collide with
/// curated packs.
pub const ESPANSO_HUB_PACK_ID_PREFIX: &str = "espanso.";

const MAX_HUB_MANIFEST_BYTES: u64 = 64 * 1024;
/// Espanso package files above this are refused rather than converted: the
/// result must fit the pack size limits with room for TOML quoting.
pub const MAX_HUB_PACKAGE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_HUB_PACKAGES: usize = 4096;
const MAX_HUB_VERSIONS: usize = 256;
const MAX_TITLE_CHARS: usize = 128;
const MAX_AUTHOR_CHARS: usize = 128;
const MAX_DESCRIPTION_CHARS: usize = 1024;
/// Converted snippets are split across files below the per-file pack limit.
const SNIPPET_CHUNK_BYTES: usize = 768 * 1024;

#[derive(Debug, Error)]
pub enum EspansoHubError {
    #[error("{0} is not an Espanso Hub checkout (no packages directory)")]
    NotAHub(PathBuf),
    #[error("{0:?} is not a valid Espanso Hub package name")]
    InvalidName(String),
    #[error("{0:?} is not a valid package version")]
    InvalidVersion(String),
    #[error("the Espanso Hub has no package named {0}")]
    NotFound(String),
    #[error("Espanso Hub package {name} has no version {version}")]
    VersionNotFound { name: String, version: String },
    #[error("Espanso Hub package {0} has no usable version")]
    NoVersions(String),
    #[error("the Espanso Hub has more than {maximum} {what}")]
    TooMany { what: &'static str, maximum: usize },
    #[error("could not read {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("{path} is not a regular file or directory, or is a symlink")]
    NotRegular { path: PathBuf },
    #[error("{path} is too large ({length} bytes; maximum is {maximum})")]
    TooLarge {
        path: PathBuf,
        length: u64,
        maximum: u64,
    },
    #[error("package manifest is invalid: {0}")]
    Manifest(String),
    #[error("package matches could not be imported: {0}")]
    Import(#[from] MigrationError),
    #[error("package has no match that converts safely ({unsupported} unsupported)")]
    NothingConverted {
        unsupported: usize,
        /// Why each match was left out; reasons never quote snippet text.
        reasons: Vec<String>,
    },
    #[error("could not write the converted pack: {0}")]
    Write(io::Error),
    #[error("converted pack is invalid: {0}")]
    Pack(#[from] PackError),
}

/// One version of one package in a hub checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EspansoHubPackage {
    pub name: String,
    pub version: String,
    pub directory: PathBuf,
}

/// Metadata shown when listing or searching a hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EspansoHubSummary {
    pub name: String,
    pub version: String,
    pub title: String,
    pub description: String,
    pub author: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Debug)]
pub struct EspansoHubConversion {
    pub package: EspansoHubPackage,
    pub inspection: PackInspection,
    pub report: EspansoImportReport,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HubManifest {
    #[serde(default)]
    name: Option<String>,
    title: String,
    #[serde(default)]
    description: String,
    version: String,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Serialize)]
struct SnippetFile<'a> {
    expansion: &'a [ExpansionConfig],
}

/// Whether `root` looks like an Espanso Hub checkout. It does not validate
/// any package.
pub fn is_espanso_hub(root: &Path) -> bool {
    real_directory(&root.join(ESPANSO_HUB_PACKAGES_DIR)).is_ok()
        && !root.join("wayexpand-pack.toml").exists()
        && !root.join("packs").exists()
}

/// A hub package name: lowercase ASCII letters, digits and hyphens, starting
/// with a letter or digit. This is narrower than Espanso's own rule on
/// purpose; it keeps the derived pack ID and file paths unambiguous.
pub fn is_valid_espanso_hub_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The pack ID a converted hub package installs under.
pub fn espanso_hub_pack_id(name: &str) -> String {
    format!("{ESPANSO_HUB_PACK_ID_PREFIX}{name}")
}

/// Find a package, choosing the highest semantic version unless one is given.
pub fn find_espanso_hub_package(
    root: &Path,
    name: &str,
    version: Option<&str>,
) -> Result<EspansoHubPackage, EspansoHubError> {
    if !is_valid_espanso_hub_name(name) {
        return Err(EspansoHubError::InvalidName(name.to_owned()));
    }
    if let Some(version) = version {
        semver::Version::parse(version)
            .map_err(|_| EspansoHubError::InvalidVersion(version.to_owned()))?;
    }
    let packages = root.join(ESPANSO_HUB_PACKAGES_DIR);
    real_directory(&packages).map_err(|_| EspansoHubError::NotAHub(root.to_owned()))?;
    let package_root = packages.join(name);
    match fs::symlink_metadata(&package_root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(EspansoHubError::NotFound(name.to_owned()))
        }
        _ => real_directory(&package_root)?,
    }
    let versions = package_versions(&package_root)?;
    let chosen = match version {
        Some(requested) => versions
            .into_iter()
            .find(|(parsed, _)| parsed.to_string() == requested)
            .ok_or_else(|| EspansoHubError::VersionNotFound {
                name: name.to_owned(),
                version: requested.to_owned(),
            })?,
        None => versions
            .into_iter()
            .max_by(|left, right| left.0.cmp(&right.0))
            .ok_or_else(|| EspansoHubError::NoVersions(name.to_owned()))?,
    };
    Ok(EspansoHubPackage {
        name: name.to_owned(),
        version: chosen.0.to_string(),
        directory: chosen.1,
    })
}

/// The latest version of every package whose manifest parses. Packages with
/// an unreadable manifest are counted in the second value, not reported.
pub fn list_espanso_hub(root: &Path) -> Result<(Vec<EspansoHubSummary>, usize), EspansoHubError> {
    let packages = root.join(ESPANSO_HUB_PACKAGES_DIR);
    real_directory(&packages).map_err(|_| EspansoHubError::NotAHub(root.to_owned()))?;
    let mut names = Vec::new();
    for entry in fs::read_dir(&packages).map_err(|source| EspansoHubError::Read {
        path: packages.clone(),
        source,
    })? {
        let entry = entry.map_err(|source| EspansoHubError::Read {
            path: packages.clone(),
            source,
        })?;
        if names.len() >= MAX_HUB_PACKAGES {
            return Err(EspansoHubError::TooMany {
                what: "packages",
                maximum: MAX_HUB_PACKAGES,
            });
        }
        if let Some(name) = entry.file_name().to_str() {
            if is_valid_espanso_hub_name(name) {
                names.push(name.to_owned());
            }
        }
    }
    names.sort();
    let mut summaries = Vec::new();
    let mut invalid = 0usize;
    for name in names {
        match find_espanso_hub_package(root, &name, None)
            .and_then(|package| read_hub_manifest(&package).map(|manifest| (package, manifest)))
        {
            Ok((package, manifest)) => summaries.push(EspansoHubSummary {
                name: package.name,
                version: package.version,
                title: manifest.title,
                description: manifest.description,
                author: manifest.author,
                tags: manifest.tags,
            }),
            Err(_) => invalid += 1,
        }
    }
    Ok((summaries, invalid))
}

/// Convert one hub package into a pack in `destination`, which must be an
/// existing, empty, private directory. The returned inspection is of the
/// written pack.
pub fn convert_espanso_hub_package(
    package: &EspansoHubPackage,
    destination: &Path,
) -> Result<EspansoHubConversion, EspansoHubError> {
    let manifest = read_hub_manifest(package)?;
    let package_file = package.directory.join(ESPANSO_HUB_PACKAGE_FILE);
    let metadata = regular_file(&package_file)?;
    if metadata.len() > MAX_HUB_PACKAGE_BYTES {
        return Err(EspansoHubError::TooLarge {
            path: package_file,
            length: metadata.len(),
            maximum: MAX_HUB_PACKAGE_BYTES,
        });
    }
    let imported = crate::migration::import_espanso_package_file(&package_file)?;
    if imported.config.expansion.is_empty() {
        return Err(EspansoHubError::NothingConverted {
            unsupported: imported.report.unsupported,
            reasons: imported
                .report
                .unsupported_matches
                .into_iter()
                .map(|unsupported| unsupported.reason)
                .collect(),
        });
    }
    let pack_manifest = PackManifest {
        format_version: 1,
        id: espanso_hub_pack_id(&package.name),
        version: package.version.clone(),
        name: manifest.title.clone(),
        publisher: manifest
            .author
            .clone()
            .unwrap_or_else(|| "Espanso Hub".to_owned()),
        license: None,
        attribution: Some(format!(
            "Converted from Espanso Hub package {} {}; unreviewed by WayExpand",
            package.name, package.version
        )),
        description: manifest.description.clone(),
        min_wayexpand_version: None,
        maintainer: None,
        compatibility: None,
        risk: None,
        verification: None,
        capabilities: None,
        allowed_actions: Vec::new(),
        review: None,
    };
    let mut expansions = imported.config.expansion;
    for expansion in &mut expansions {
        expansion.id = stable_expansion_id(package, &expansion.trigger);
    }
    write_pack(destination, &pack_manifest, &expansions)?;
    let inspection = inspect_pack(destination)?;
    Ok(EspansoHubConversion {
        package: package.clone(),
        inspection,
        report: imported.report,
    })
}

/// A UUID-shaped ID derived from the package, version and trigger, so that
/// converting the same package twice gives byte-identical packs (and the
/// same fingerprint). Triggers are unique after validation, so IDs are too.
fn stable_expansion_id(package: &EspansoHubPackage, trigger: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in [
        "wayexpand-espanso-hub-v1",
        &package.name,
        &package.version,
        trigger,
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

fn write_pack(
    destination: &Path,
    manifest: &PackManifest,
    expansions: &[ExpansionConfig],
) -> Result<(), EspansoHubError> {
    let manifest_text = toml::to_string_pretty(manifest)
        .map_err(|error| EspansoHubError::Write(io::Error::other(error)))?;
    fs::write(destination.join("wayexpand-pack.toml"), manifest_text)
        .map_err(EspansoHubError::Write)?;
    let snippets = destination.join("snippets");
    fs::create_dir(&snippets).map_err(EspansoHubError::Write)?;
    let mut chunk_start = 0usize;
    let mut chunk_bytes = 0usize;
    let mut file_number = 0usize;
    let mut flush = |start: usize, end: usize| -> Result<(), EspansoHubError> {
        file_number += 1;
        let text = toml::to_string_pretty(&SnippetFile {
            expansion: &expansions[start..end],
        })
        .map_err(|error| EspansoHubError::Write(io::Error::other(error)))?;
        fs::write(
            snippets.join(format!("espanso-{file_number:03}.toml")),
            text,
        )
        .map_err(EspansoHubError::Write)
    };
    for (index, expansion) in expansions.iter().enumerate() {
        let size = toml::to_string(&SnippetFile {
            expansion: std::slice::from_ref(expansion),
        })
        .map_err(|error| EspansoHubError::Write(io::Error::other(error)))?
        .len();
        if chunk_bytes > 0 && chunk_bytes + size > SNIPPET_CHUNK_BYTES {
            flush(chunk_start, index)?;
            chunk_start = index;
            chunk_bytes = 0;
        }
        chunk_bytes += size;
    }
    flush(chunk_start, expansions.len())
}

fn package_versions(
    package_root: &Path,
) -> Result<Vec<(semver::Version, PathBuf)>, EspansoHubError> {
    let mut versions = Vec::new();
    for entry in fs::read_dir(package_root).map_err(|source| EspansoHubError::Read {
        path: package_root.to_owned(),
        source,
    })? {
        let entry = entry.map_err(|source| EspansoHubError::Read {
            path: package_root.to_owned(),
            source,
        })?;
        if versions.len() >= MAX_HUB_VERSIONS {
            return Err(EspansoHubError::TooMany {
                what: "versions of one package",
                maximum: MAX_HUB_VERSIONS,
            });
        }
        let path = entry.path();
        let Some(Ok(version)) = entry.file_name().to_str().map(semver::Version::parse) else {
            continue;
        };
        if real_directory(&path).is_ok() {
            versions.push((version, path));
        }
    }
    Ok(versions)
}

fn read_hub_manifest(package: &EspansoHubPackage) -> Result<HubManifest, EspansoHubError> {
    let path = package.directory.join(ESPANSO_HUB_MANIFEST_FILE);
    let text = read_bounded(&path, MAX_HUB_MANIFEST_BYTES)?;
    let mut manifest: HubManifest = serde_saphyr::from_str(&text)
        .map_err(|error| EspansoHubError::Manifest(error.to_string()))?;
    if manifest
        .name
        .as_deref()
        .is_some_and(|name| name != package.name)
    {
        return Err(EspansoHubError::Manifest(
            "the manifest name differs from the package directory".into(),
        ));
    }
    if semver::Version::parse(manifest.version.trim())
        .map_or(true, |version| version.to_string() != package.version)
    {
        return Err(EspansoHubError::Manifest(
            "the manifest version differs from the version directory".into(),
        ));
    }
    manifest.title = display_text(&manifest.title, MAX_TITLE_CHARS, "title")?;
    if manifest.title.is_empty() {
        return Err(EspansoHubError::Manifest("the title is empty".into()));
    }
    manifest.description =
        display_text(&manifest.description, MAX_DESCRIPTION_CHARS, "description")?;
    manifest.author = match manifest.author.as_deref() {
        Some(author) => Some(display_text(author, MAX_AUTHOR_CHARS, "author")?)
            .filter(|author| !author.is_empty()),
        None => None,
    };
    let mut tags = Vec::new();
    for tag in manifest.tags.iter().take(32) {
        let tag = display_text(tag, 64, "tag")?;
        if !tag.is_empty() {
            tags.push(tag);
        }
    }
    manifest.tags = tags;
    manifest.homepage = None;
    Ok(manifest)
}

/// Collapse whitespace (folded YAML keeps newlines) and refuse any other
/// control or bidirectional-override character, since this text is shown in
/// terminals before a trust decision.
fn display_text(value: &str, maximum: usize, field: &str) -> Result<String, EspansoHubError> {
    if value
        .chars()
        .any(|c| (c.is_control() && !c.is_whitespace()) || is_bidi_control(c))
    {
        return Err(EspansoHubError::Manifest(format!(
            "the {field} contains control characters"
        )));
    }
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > maximum {
        return Err(EspansoHubError::Manifest(format!(
            "the {field} is longer than {maximum} characters"
        )));
    }
    Ok(collapsed)
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn real_directory(path: &Path) -> Result<(), EspansoHubError> {
    let metadata = fs::symlink_metadata(path).map_err(|source| EspansoHubError::Read {
        path: path.to_owned(),
        source,
    })?;
    if metadata.file_type().is_dir() {
        Ok(())
    } else {
        Err(EspansoHubError::NotRegular {
            path: path.to_owned(),
        })
    }
}

fn regular_file(path: &Path) -> Result<fs::Metadata, EspansoHubError> {
    let metadata = fs::symlink_metadata(path).map_err(|source| EspansoHubError::Read {
        path: path.to_owned(),
        source,
    })?;
    if metadata.file_type().is_file() {
        Ok(metadata)
    } else {
        Err(EspansoHubError::NotRegular {
            path: path.to_owned(),
        })
    }
}

fn read_bounded(path: &Path, maximum: u64) -> Result<String, EspansoHubError> {
    let read_error = |source| EspansoHubError::Read {
        path: path.to_owned(),
        source,
    };
    let descriptor = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )
    .map_err(|error| read_error(error.into()))?;
    let mut file = fs::File::from(descriptor);
    let metadata = file.metadata().map_err(read_error)?;
    if !metadata.file_type().is_file() {
        return Err(EspansoHubError::NotRegular {
            path: path.to_owned(),
        });
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(maximum + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > maximum {
        return Err(EspansoHubError::TooLarge {
            path: path.to_owned(),
            length: bytes.len() as u64,
            maximum,
        });
    }
    String::from_utf8(bytes)
        .map_err(|error| read_error(io::Error::new(io::ErrorKind::InvalidData, error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir() -> TempDir {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "wayexpand-espanso-hub-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        TempDir(path)
    }

    fn hub() -> TempDir {
        temp_dir()
    }

    fn add_package(root: &Path, name: &str, version: &str, manifest: &str, package: &str) {
        let directory = root.join("packages").join(name).join(version);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("_manifest.yml"), manifest).unwrap();
        fs::write(directory.join("package.yml"), package).unwrap();
    }

    fn manifest(name: &str, version: &str) -> String {
        format!(
            "name: {name}\ntitle: Greetings\ndescription: >-\n  Friendly\n  greetings.\nversion: {version}\nauthor: Someone\nhomepage: https://example.invalid/\ntags: [\"greeting\"]\n"
        )
    }

    #[test]
    fn picks_the_highest_version_and_converts_safe_matches_only() {
        let root = hub();
        add_package(
            root.path(),
            "greetings",
            "0.9.0",
            &manifest("greetings", "0.9.0"),
            "matches:\n  - trigger: ':old'\n    replace: Old\n",
        );
        add_package(
            root.path(),
            "greetings",
            "0.10.0",
            &manifest("greetings", "0.10.0"),
            "matches:\n  - trigger: ':hi'\n    replace: Hello there\n  - trigger: ':run'\n    replace: '{{output}}'\n    vars:\n      - name: output\n        type: shell\n        params:\n          cmd: rm -rf ~\n",
        );
        assert!(is_espanso_hub(root.path()));
        let package = find_espanso_hub_package(root.path(), "greetings", None).unwrap();
        assert_eq!(package.version, "0.10.0");
        let out = temp_dir();
        let converted = convert_espanso_hub_package(&package, out.path()).unwrap();
        let manifest = &converted.inspection.manifest;
        assert_eq!(manifest.id, "espanso.greetings");
        assert_eq!(manifest.version, "0.10.0");
        assert_eq!(manifest.name, "Greetings");
        assert_eq!(manifest.publisher, "Someone");
        assert_eq!(manifest.description, "Friendly greetings.");
        assert!(manifest.review.is_none());
        assert_eq!(converted.inspection.expansion_count, 1);
        assert_eq!(converted.inspection.command_count, 0);
        assert_eq!(converted.report.unsupported, 1);
        let again = temp_dir();
        let second = convert_espanso_hub_package(&package, again.path()).unwrap();
        assert_eq!(
            converted.inspection.fingerprint,
            second.inspection.fingerprint
        );
        let snippets = fs::read_to_string(out.path().join("snippets/espanso-001.toml")).unwrap();
        assert!(snippets.contains("Hello there"));
        assert!(!snippets.contains("rm -rf"));
    }

    #[test]
    fn a_requested_version_must_exist() {
        let root = hub();
        add_package(
            root.path(),
            "greetings",
            "1.0.0",
            &manifest("greetings", "1.0.0"),
            "matches:\n  - trigger: ':hi'\n    replace: Hi\n",
        );
        assert!(matches!(
            find_espanso_hub_package(root.path(), "greetings", Some("2.0.0")),
            Err(EspansoHubError::VersionNotFound { .. })
        ));
        assert!(matches!(
            find_espanso_hub_package(root.path(), "missing", None),
            Err(EspansoHubError::NotFound(_))
        ));
        assert!(matches!(
            find_espanso_hub_package(root.path(), "../etc", None),
            Err(EspansoHubError::InvalidName(_))
        ));
    }

    #[test]
    fn manifests_that_disagree_with_their_directory_or_carry_controls_are_refused() {
        let root = hub();
        let package = "matches:\n  - trigger: ':hi'\n    replace: Hi\n";
        add_package(
            root.path(),
            "wrong-name",
            "1.0.0",
            &manifest("other", "1.0.0"),
            package,
        );
        add_package(
            root.path(),
            "wrong-version",
            "1.0.0",
            &manifest("wrong-version", "1.0.1"),
            package,
        );
        add_package(
            root.path(),
            "escape",
            "1.0.0",
            "title: \"Bad\\e[31m\"\nversion: 1.0.0\n",
            package,
        );
        add_package(
            root.path(),
            "unknown-field",
            "1.0.0",
            "title: X\nversion: 1.0.0\nscript: run-me\n",
            package,
        );
        for name in ["wrong-name", "wrong-version", "escape", "unknown-field"] {
            let found = find_espanso_hub_package(root.path(), name, None).unwrap();
            let out = temp_dir();
            assert!(
                matches!(
                    convert_espanso_hub_package(&found, out.path()),
                    Err(EspansoHubError::Manifest(_))
                ),
                "{name}"
            );
        }
        let (listed, invalid) = list_espanso_hub(root.path()).unwrap();
        assert!(listed.is_empty());
        assert_eq!(invalid, 4);
    }

    #[test]
    fn symlinked_package_files_are_not_followed() {
        let root = hub();
        add_package(
            root.path(),
            "linked",
            "1.0.0",
            &manifest("linked", "1.0.0"),
            "matches: []\n",
        );
        let outside = root.path().join("secret.yml");
        fs::write(
            &outside,
            "matches:\n  - trigger: ':x'\n    replace: secret\n",
        )
        .unwrap();
        let package_file = root.path().join("packages/linked/1.0.0/package.yml");
        fs::remove_file(&package_file).unwrap();
        std::os::unix::fs::symlink(&outside, &package_file).unwrap();
        let found = find_espanso_hub_package(root.path(), "linked", None).unwrap();
        let out = temp_dir();
        assert!(matches!(
            convert_espanso_hub_package(&found, out.path()),
            Err(EspansoHubError::NotRegular { .. })
        ));
    }

    #[test]
    fn a_package_with_nothing_convertible_is_refused() {
        let root = hub();
        add_package(
            root.path(),
            "scripts",
            "1.0.0",
            &manifest("scripts", "1.0.0"),
            "matches:\n  - trigger: ':run'\n    replace: '{{o}}'\n    vars:\n      - name: o\n        type: script\n        params:\n          args: [python, x.py]\n",
        );
        let found = find_espanso_hub_package(root.path(), "scripts", None).unwrap();
        let out = temp_dir();
        assert!(matches!(
            convert_espanso_hub_package(&found, out.path()),
            Err(EspansoHubError::NothingConverted { unsupported: 1, ref reasons })
                if reasons.len() == 1
        ));
    }

    #[test]
    fn large_packages_are_split_across_snippet_files() {
        let root = hub();
        let mut package = String::from("matches:\n");
        let long = "x".repeat(4000);
        for index in 0..400 {
            package.push_str(&format!(
                "  - trigger: ':t{index}'\n    replace: '{long}'\n"
            ));
        }
        add_package(
            root.path(),
            "big",
            "1.0.0",
            &manifest("big", "1.0.0"),
            &package,
        );
        let found = find_espanso_hub_package(root.path(), "big", None).unwrap();
        let out = temp_dir();
        let converted = convert_espanso_hub_package(&found, out.path()).unwrap();
        assert_eq!(converted.inspection.expansion_count, 400);
        assert!(converted.inspection.snippet_files >= 2);
    }
}
