//! The library the daemon and the IBus engine actually serve.
//!
//! Front ends that answer "what would expand?", validate an edit, or check a
//! pack, sync or import against the served library must all load it the
//! same way. This module is that one loader: the rule for when the standard
//! layers apply, a read-only load of the primary file (no legacy-ID
//! migration or other write), the fleet merge with setting provenance taken
//! from the exact source text, administrator policy, and a retry when a
//! layer changes mid-merge. A candidate mode substitutes staged layers so a
//! mutation can validate its result before publishing it.

use std::path::Path;

use crate::fleet::{CandidateLayers, FleetConfig, FleetError};
use crate::{Config, ConfigError, OrganizationPolicy};

const CONSISTENCY_ATTEMPTS: usize = 3;

/// Whether the standard layers (organization snippets, the user's
/// `snippets.d`, installed packs) are served on top of `path`. This is the
/// one rule every component uses: the daemon, the IBus engine (and its
/// application profiles, which get layers exactly when the primary does),
/// the CLI, the GUI and the picker (WX-1229-05).
///
/// - `WAYEXPAND_CONFIG` set: never. It selects a library to serve alone,
///   even when it names the default file. (`default_config_path()` returns
///   `WAYEXPAND_CONFIG` when set, so it cannot be compared with here.)
/// - Otherwise, exactly when `path` is the default library: the same path,
///   or any path that resolves to the same file (an explicit argument, a
///   relative path from inside the configuration directory, a symlinked
///   configuration directory). How the path was given does not matter.
/// - A profile library of the default library (`profiles/<name>.toml`
///   beside it) is served the same way: the daemon and the IBus engine
///   serve a profile with the layers exactly when its primary gets them, so
///   an edit to a profile must be checked against them too. A custom
///   primary kept beside the default file shares this `profiles/`
///   directory, so a path alone cannot tell whose profile it is; it follows
///   the default library, which the bundled units serve. To serve such a
///   primary and its profiles alone, use `WAYEXPAND_CONFIG` or keep the
///   custom primary in its own directory.
/// - Any other file, even one next to the default, is served alone.
///
/// A default library that does not exist yet matches only by its literal
/// path, since nothing can be resolved.
pub fn serves_standard_layers(path: &Path) -> bool {
    if std::env::var_os("WAYEXPAND_CONFIG").is_some() {
        return false;
    }
    let default = crate::default_config_path();
    same_file(path, &default) || is_default_profile_library(path, &default)
}

fn same_file(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (std::fs::canonicalize(left), std::fs::canonicalize(right)),
            (Ok(left), Ok(right)) if left == right
        )
}

/// `<default directory>/profiles/<name>.toml`, other than the assignment
/// file, which is not a library.
fn is_default_profile_library(path: &Path, default: &Path) -> bool {
    if !(path
        .extension()
        .is_some_and(|extension| extension == "toml")
        && path
            .file_stem()
            .is_some_and(|stem| !stem.is_empty() && stem != "applications"))
    {
        return false;
    }
    // Resolve the containing directory, so `work.toml` or `./work.toml`
    // given from inside `profiles/` is recognized too.
    let directory = parent_or_current(path);
    let directory = std::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    directory.file_name().is_some_and(|name| name == "profiles")
        && same_file(parent_or_current(&directory), parent_or_current(default))
}

/// A path's directory; `.` for a bare file name (whose parent is "").
fn parent_or_current(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Why the served library could not be loaded. [`Self::safe_summary`] never
/// includes snippet content.
#[derive(Debug, thiserror::Error)]
pub enum EffectiveLibraryError {
    #[error("organization policy could not be loaded: {0}")]
    Policy(String),
    #[error("{0}")]
    Primary(ConfigError),
    #[error("{0}")]
    Layers(FleetError),
    #[error("{0}")]
    AdministratorPolicy(ConfigError),
    #[error("the snippet layers kept changing while being read")]
    Unstable,
}

impl EffectiveLibraryError {
    pub fn safe_summary(&self) -> String {
        match self {
            // Policy load errors describe the policy file, never snippets.
            Self::Policy(error) => format!("organization policy could not be loaded: {error}"),
            Self::Primary(error) => error.safe_summary(),
            Self::Layers(error) => format!(
                "the library does not load with its other layers (snippets.d, installed packs or organization snippets): {}",
                error.safe_summary()
            ),
            Self::AdministratorPolicy(error) => error.safe_summary(),
            Self::Unstable => self.to_string(),
        }
    }
}

/// The served library for one primary configuration file.
#[derive(Debug, Clone)]
pub struct EffectiveLibrary {
    /// The configuration as served: merged and with administrator policy.
    pub config: Config,
    /// Whether the standard layers were merged (see
    /// [`serves_standard_layers`]).
    pub layered: bool,
    /// The fleet merge, with provenance, when layered.
    pub fleet: Option<FleetConfig>,
}

impl EffectiveLibrary {
    /// Load what the daemon serves for `path`, with the installed
    /// organization policy.
    pub fn load(path: &Path) -> Result<Self, EffectiveLibraryError> {
        let policy = crate::load_organization_policy().map_err(EffectiveLibraryError::Policy)?;
        Self::load_with_policy(path, &policy)
    }

    /// Load what the daemon serves for `path` under `policy`.
    pub fn load_with_policy(
        path: &Path,
        policy: &OrganizationPolicy,
    ) -> Result<Self, EffectiveLibraryError> {
        Self::load_candidate(path, policy, &Candidate::default())
    }

    /// Load what the daemon would serve for `path` if the candidate's
    /// staged files replaced the installed ones. A candidate for a library
    /// that does not serve layers still validates its primary file.
    pub fn load_candidate(
        path: &Path,
        policy: &OrganizationPolicy,
        candidate: &Candidate<'_>,
    ) -> Result<Self, EffectiveLibraryError> {
        let primary = candidate.primary.unwrap_or(path);
        let layered = serves_standard_layers(path);
        for _ in 0..CONSISTENCY_ATTEMPTS {
            let loaded = Config::load_read_only(primary).map_err(EffectiveLibraryError::Primary)?;
            let source = loaded.source().to_owned();
            match Self::merge_once(layered, policy, loaded.config, &source, &candidate.layers)? {
                Some(library) => return Ok(library),
                None => continue,
            }
        }
        Err(EffectiveLibraryError::Unstable)
    }

    /// What the daemon would serve for `path` if its primary file held
    /// `config` (validated from `source`, whose exact text decides which
    /// settings were set explicitly). An editor checks a save with this
    /// before writing it.
    pub fn with_primary(
        path: &Path,
        policy: &OrganizationPolicy,
        config: Config,
        source: &str,
    ) -> Result<Self, EffectiveLibraryError> {
        let layered = serves_standard_layers(path);
        for _ in 0..CONSISTENCY_ATTEMPTS {
            if let Some(library) = Self::merge_once(
                layered,
                policy,
                config.clone(),
                source,
                &CandidateLayers::default(),
            )? {
                return Ok(library);
            }
        }
        Err(EffectiveLibraryError::Unstable)
    }

    /// [`Self::with_primary`] for an editor holding `config` that was loaded
    /// as `revision` and changed only in ways that do not add or remove
    /// settings (snippet edits). The revision's exact text decides which
    /// settings were set explicitly, so a setting the user set to its
    /// default value still overrides a layer's recommendation, exactly as
    /// the daemon resolves it.
    pub fn with_primary_revision(
        path: &Path,
        policy: &OrganizationPolicy,
        config: Config,
        revision: &crate::ConfigRevision,
    ) -> Result<Self, EffectiveLibraryError> {
        Self::with_primary(path, policy, config, revision.source())
    }

    /// The served snippets that do not come from `primary` as written:
    /// entries of other layers (`snippets.d`, organization snippets,
    /// installed packs), including a layer entry that overrides a primary
    /// snippet by stable ID. An import treats them as existing snippets, so
    /// a trigger the served library reserves is skipped as a conflict
    /// instead of breaking the library. An override keeps the primary's ID
    /// (it replaces that snippet in place) but can change its trigger, so
    /// it is returned too: the served library reserves the override's
    /// trigger, not the primary's (WX-1229-04). Callers that combine these
    /// with the primary for validation must skip entries whose ID the
    /// primary already has. Empty when the library is not layered.
    pub fn layer_expansions(&self, primary: &Config) -> Vec<crate::ExpansionConfig> {
        let Some(fleet) = self.fleet.as_ref() else {
            return Vec::new();
        };
        let primary_by_id: std::collections::HashMap<&str, &crate::ExpansionConfig> = primary
            .expansion
            .iter()
            .map(|expansion| (expansion.id.as_str(), expansion))
            .collect();
        fleet
            .config
            .expansion
            .iter()
            .filter(|expansion| {
                fleet.expansions_source.contains_key(&expansion.trigger)
                    && primary_by_id.get(expansion.id.as_str()) != Some(expansion)
            })
            .cloned()
            .collect()
    }

    /// One merge attempt; `None` when a layer changed during it.
    fn merge_once(
        layered: bool,
        policy: &OrganizationPolicy,
        config: Config,
        source: &str,
        layers: &CandidateLayers<'_>,
    ) -> Result<Option<Self>, EffectiveLibraryError> {
        if !layered {
            let mut config = config;
            config
                .apply_administrator_policy(policy)
                .map_err(EffectiveLibraryError::AdministratorPolicy)?;
            return Ok(Some(Self {
                config,
                layered,
                fleet: None,
            }));
        }
        let before = FleetConfig::standard_source_signature_for_policy(policy);
        // Inspection and candidate validation never write to layer files.
        let fleet = FleetConfig::load_standard_candidate(
            config,
            source,
            policy,
            layers,
            crate::LibraryLoadMode::ValidateCandidate,
        )
        .map_err(EffectiveLibraryError::Layers)?;
        if before != FleetConfig::standard_source_signature_for_policy(policy) {
            return Ok(None);
        }
        Ok(Some(Self {
            config: fleet.config.clone(),
            layered,
            fleet: Some(fleet),
        }))
    }
}

/// Staged replacements for the installed files of a library.
#[derive(Debug, Default, Clone, Copy)]
pub struct Candidate<'a> {
    /// A staged primary file in place of `path`.
    pub primary: Option<&'a Path>,
    /// Staged layers in place of installed ones.
    pub layers: CandidateLayers<'a>,
}

impl<'a> Candidate<'a> {
    /// A whole staged library directory (primary and `snippets.d`), as a
    /// library sync produces.
    pub fn staged_library(primary: &'a Path, snippets: &'a Path) -> Self {
        Self {
            primary: Some(primary),
            layers: CandidateLayers {
                user: Some(snippets),
                pack: None,
            },
        }
    }

    /// A staged pack directory replacing or adding pack `id`.
    pub fn staged_pack(id: &'a str, directory: &'a Path) -> Self {
        Self {
            primary: None,
            layers: CandidateLayers {
                user: None,
                pack: Some((id, directory)),
            },
        }
    }

    /// A staged primary file only, as an editor save produces.
    pub fn staged_primary(primary: &'a Path) -> Self {
        Self {
            primary: Some(primary),
            layers: CandidateLayers::default(),
        }
    }
}

/// Compare a candidate's result with the library as it is now. An error
/// the current library already has is not the candidate's fault and does
/// not block it; a new or different one does. Returns the candidate's
/// error when it should be refused.
pub fn candidate_regresses(
    current: &Result<EffectiveLibrary, EffectiveLibraryError>,
    candidate: Result<EffectiveLibrary, EffectiveLibraryError>,
) -> Option<EffectiveLibraryError> {
    match (current, candidate) {
        (_, Ok(_)) => None,
        // Compared in full (not by safe summary, which hides triggers and
        // would equate two different duplicate triggers). Never displayed.
        (Err(current), Err(error)) if current.to_string() == error.to_string() => None,
        (_, Err(error)) => Some(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_private(path: &Path, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn temp_library(name: &str, text: &str) -> std::path::PathBuf {
        let directory =
            std::env::temp_dir().join(format!("wx-effective-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("custom.toml");
        write_private(&path, text);
        path
    }

    const VALID: &str = "[[expansion]]\ntrigger = \";a\"\nreplacement = \"b\"\n";
    const INVALID: &str = "[[expansion]]\ntrigger = \";a\"\n";

    /// An explicit path is served alone, exactly like the daemon started
    /// with that path.
    #[test]
    fn an_explicit_library_is_served_without_layers() {
        let path = temp_library("explicit", VALID);
        assert!(!serves_standard_layers(&path));
        let library =
            EffectiveLibrary::load_with_policy(&path, &OrganizationPolicy::default()).unwrap();
        assert!(!library.layered && library.fleet.is_none());
        assert_eq!(library.config.expansion.len(), 1);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Loading never writes: a legacy configuration without IDs is not
    /// migrated in place.
    #[test]
    fn loading_does_not_rewrite_the_primary_file() {
        let path = temp_library("read-only", VALID);
        let before = std::fs::read(&path).unwrap();
        EffectiveLibrary::load_with_policy(&path, &OrganizationPolicy::default()).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect();
        assert_eq!(leftovers, ["custom.toml"]);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_staged_primary_is_validated_in_place_of_the_installed_one() {
        let path = temp_library("candidate", VALID);
        let staged = path.with_file_name("staged.toml");
        write_private(&staged, INVALID);
        let policy = OrganizationPolicy::default();
        assert!(EffectiveLibrary::load_candidate(
            &path,
            &policy,
            &Candidate::staged_primary(&staged)
        )
        .is_err());
        assert!(EffectiveLibrary::load_with_policy(&path, &policy).is_ok());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Only a new or different error refuses a candidate; the same error
    /// the library already had does not, and a candidate that loads never
    /// regresses.
    #[test]
    fn only_a_new_or_different_error_is_a_regression() {
        let path = temp_library("regression", INVALID);
        let other = path.with_file_name("other.toml");
        write_private(&other, "not = [toml");
        let good = path.with_file_name("good.toml");
        write_private(&good, VALID);
        let policy = OrganizationPolicy::default();
        let current = EffectiveLibrary::load_with_policy(&path, &policy);
        assert!(current.is_err());
        let same = EffectiveLibrary::load_with_policy(&path, &policy);
        assert!(candidate_regresses(&current, same).is_none());
        let fixed =
            EffectiveLibrary::load_candidate(&path, &policy, &Candidate::staged_primary(&good));
        assert!(candidate_regresses(&current, fixed).is_none());
        let different =
            EffectiveLibrary::load_candidate(&path, &policy, &Candidate::staged_primary(&other));
        assert!(candidate_regresses(&current, different).is_some());
        let healthy =
            EffectiveLibrary::load_candidate(&path, &policy, &Candidate::staged_primary(&good));
        let broken =
            EffectiveLibrary::load_candidate(&path, &policy, &Candidate::staged_primary(&other));
        assert!(candidate_regresses(&healthy, broken).is_some());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
