/// Fleet configuration: multi-layer, policy-driven snippet management.
///
/// Enables organizations to deploy company-wide snippets without owning users'
/// personal configurations. Layers are merged in deterministic order:
///
/// 1. `/etc/wayexpand/snippets.d/` (organization snippets, root-owned)
/// 2. `snippets.d/` next to the default configuration (user personal
///    snippets; `~/.config/wayexpand/snippets.d/` unless `XDG_CONFIG_HOME`
///    or `WAYEXPAND_CONFIG` moves the configuration)
/// 3. `~/.local/share/wayexpand/packs/` (optional curated packs)
///
/// Each layer is a directory of .toml files. Within a layer, files are merged
/// alphabetically.
///
/// ## Precedence and Conflict Resolution
///
/// **Expansion triggers and hotkey chords:** Duplicate triggers are rejected
/// unless the expansion UUID matches, in which case the later layer updates
/// that same snippet (including its trigger). Duplicate hotkey chords remain
/// fail-closed.
///
/// **Settings:** Settings merge field by field. User settings override
/// organization defaults, and pack settings provide defaults only. Within a
/// category, later files override earlier. Administrator enforcement remains
/// in `/etc/wayexpand/policy.toml`.
///
/// **Organization policy:** Security policy is not part of fleet layers. The
/// daemon loads it exclusively from `/etc/wayexpand/policy.toml`.
///
/// **Base config:** Prepended first (lowest priority for expansions/hotkeys).
/// Base settings are user settings and override organization and pack defaults.
use crate::{Config, ConfigError, OrganizationPolicy};
use serde::{Deserialize, Serialize};
use std::{
    collections::{hash_map::DefaultHasher, BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    hash::{Hash, Hasher},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use thiserror::Error;

mod discovery;
use crate::limits::{
    MAX_FLEET_EXPANSION_CANDIDATES, MAX_FLEET_HOTKEY_CANDIDATES, MAX_FLEET_PACKS,
    MAX_FLEET_SOURCE_BYTES,
};
#[cfg(test)]
use discovery::{discover_layer_dirs, discover_pack_dirs};
use discovery::{
    discover_layer_files, discover_pack_source_files, pack_name, settings_source_allowed,
    standard_layer_dirs_with_budget, DiscoveryBudget,
};

/// Errors that can occur during fleet configuration merging.
#[derive(Debug, Error)]
pub enum FleetError {
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("duplicate trigger: {message} (first defined in {existing_file})")]
    DuplicateTrigger {
        trigger: String,
        message: String,
        existing_file: String,
    },
    #[error("duplicate hotkey: {message} (first defined in {existing_file})")]
    DuplicateHotkey {
        chord: String,
        message: String,
        existing_file: String,
    },
    #[error("organization policy is not allowed in fleet layer file {file}; use /etc/wayexpand/policy.toml")]
    OrganizationPolicyInLayer { file: String },
    #[error("organization fleet path {path} is not owned by root (uid {uid})")]
    OrganizationPathNotRootOwned { path: String, uid: u32 },
    #[error("organization fleet directory {path} must be a real, non-writable directory")]
    InvalidOrganizationDirectory { path: String },
    #[error("fleet {resource} limit exceeded (maximum {maximum})")]
    LimitExceeded {
        resource: &'static str,
        maximum: usize,
    },
}

impl FleetError {
    /// A description safe for logs and terminals: like
    /// `ConfigError::safe_summary`, it never echoes a trigger, which can be
    /// snippet content. File paths and hotkey chords are kept, since they
    /// identify the conflicting layer without revealing what it expands to.
    pub fn safe_summary(&self) -> String {
        match self {
            Self::Config(error) => error.safe_summary(),
            Self::DuplicateTrigger { existing_file, .. } => {
                format!("duplicate trigger (first defined in {existing_file})")
            }
            Self::DuplicateHotkey {
                chord,
                existing_file,
                ..
            } => format!("duplicate hotkey {chord} (first defined in {existing_file})"),
            Self::OrganizationPolicyInLayer { .. }
            | Self::OrganizationPathNotRootOwned { .. }
            | Self::InvalidOrganizationDirectory { .. }
            | Self::LimitExceeded { .. } => self.to_string(),
        }
    }
}

/// Bound discovery before any fleet source is parsed. This includes signed
/// pack metadata and review fixtures because they participate in trust
/// decisions and are read during pack verification.
/// Layers a candidate library takes from somewhere other than the installed
/// locations; see [`FleetConfig::load_standard_candidate`].
#[derive(Debug, Default, Clone, Copy)]
pub struct CandidateLayers<'a> {
    /// The user `snippets.d` directory of the candidate (for a library sync,
    /// the staged tree's), replacing the installed one.
    pub user: Option<&'a Path>,
    /// A pack id and its staged directory, replacing (or adding) that pack.
    pub pack: Option<(&'a str, &'a Path)>,
}

impl CandidateLayers<'_> {
    fn apply(&self, sources: &mut Vec<(PathBuf, String)>) {
        if let Some(user) = self.user {
            let name = Layer::User.name();
            match sources.iter_mut().find(|(_, layer)| layer == name) {
                Some(entry) => entry.0 = user.to_path_buf(),
                None => {
                    // The user layer sits after organization, before packs.
                    let at = sources
                        .iter()
                        .position(|(_, layer)| layer.starts_with("pack:"))
                        .unwrap_or(sources.len());
                    sources.insert(at, (user.to_path_buf(), name.to_owned()));
                }
            }
        }
        if let Some((name, directory)) = self.pack {
            substitute_pack_source(sources, &format!("pack:{name}"), directory);
        }
    }
}

/// Point the layer `label` (`pack:<name>`) at `candidate`, or add it in
/// discovery (name) order among the named packs when it is not installed.
fn substitute_pack_source(sources: &mut Vec<(PathBuf, String)>, label: &str, candidate: &Path) {
    if let Some(entry) = sources.iter_mut().find(|(_, layer)| layer == label) {
        entry.0 = candidate.to_path_buf();
        return;
    }
    let at = sources
        .iter()
        .position(|(_, layer)| {
            layer.starts_with("pack:") && layer != "pack:root" && layer.as_str() > label
        })
        .unwrap_or(sources.len());
    sources.insert(at, (candidate.to_path_buf(), label.to_owned()));
}

#[cfg(test)]
mod candidate_tests {
    use super::*;

    fn sources() -> Vec<(PathBuf, String)> {
        [
            "organization",
            "user",
            "pack:root",
            "pack:alpha",
            "pack:gamma",
        ]
        .into_iter()
        .map(|layer| (PathBuf::from(format!("/{layer}")), layer.to_owned()))
        .collect()
    }

    #[test]
    fn an_installed_pack_is_replaced_by_its_candidate() {
        let mut sources = sources();
        substitute_pack_source(&mut sources, "pack:alpha", Path::new("/staged"));
        assert_eq!(sources.len(), 5);
        assert_eq!(
            sources[3],
            (PathBuf::from("/staged"), "pack:alpha".to_owned())
        );
    }

    #[test]
    fn a_candidate_user_layer_replaces_or_is_inserted_before_packs() {
        let mut replaced = sources();
        CandidateLayers {
            user: Some(Path::new("/staged/snippets.d")),
            pack: None,
        }
        .apply(&mut replaced);
        assert_eq!(
            replaced[1],
            (PathBuf::from("/staged/snippets.d"), "user".to_owned())
        );
        let mut inserted: Vec<_> = sources().into_iter().filter(|(_, l)| l != "user").collect();
        CandidateLayers {
            user: Some(Path::new("/staged/snippets.d")),
            pack: None,
        }
        .apply(&mut inserted);
        let layers: Vec<&str> = inserted.iter().map(|(_, layer)| layer.as_str()).collect();
        assert_eq!(
            layers,
            [
                "organization",
                "user",
                "pack:root",
                "pack:alpha",
                "pack:gamma"
            ]
        );
    }

    #[test]
    fn a_new_pack_is_added_in_name_order() {
        let mut sources = sources();
        substitute_pack_source(&mut sources, "pack:beta", Path::new("/staged"));
        let layers: Vec<&str> = sources.iter().map(|(_, layer)| layer.as_str()).collect();
        assert_eq!(
            layers,
            [
                "organization",
                "user",
                "pack:root",
                "pack:alpha",
                "pack:beta",
                "pack:gamma"
            ]
        );
        substitute_pack_source(&mut sources, "pack:zeta", Path::new("/z"));
        assert_eq!(sources.last().unwrap().1, "pack:zeta");
    }
}

fn preflight_sources(
    sources: &[(PathBuf, String)],
    policy: &OrganizationPolicy,
    base_source_bytes: Option<u64>,
) -> Result<(), FleetError> {
    let mut budget = if base_source_bytes.is_some() {
        DiscoveryBudget::with_base_file()
    } else {
        DiscoveryBudget::default()
    };
    preflight_sources_with_budget(sources, policy, base_source_bytes, &mut budget)
}

fn preflight_sources_with_budget(
    sources: &[(PathBuf, String)],
    policy: &OrganizationPolicy,
    base_source_bytes: Option<u64>,
    budget: &mut DiscoveryBudget,
) -> Result<(), FleetError> {
    let mut bytes = base_source_bytes.unwrap_or_default();
    let mut packs = BTreeSet::new();
    let mut seen_paths = HashSet::new();

    for (directory, layer) in sources {
        let is_pack = layer.starts_with("pack:");
        if is_pack {
            let name = layer.strip_prefix("pack:").unwrap_or_default();
            if policy.safe_mode && !policy.pack_allowed(name) {
                continue;
            }
            packs.insert(name.to_owned());
            if packs.len() > MAX_FLEET_PACKS {
                return Err(FleetError::LimitExceeded {
                    resource: "pack count",
                    maximum: MAX_FLEET_PACKS,
                });
            }
        }

        let paths = if is_pack {
            discover_pack_source_files(directory, budget)?
        } else {
            discover_layer_files(directory, layer == "organization", budget)?
        };
        for path in paths {
            if !seen_paths.insert(path.clone()) {
                continue;
            }
            let metadata = fs::metadata(&path).map_err(|source| {
                FleetError::Config(ConfigError::Read {
                    path: path.display().to_string(),
                    source,
                })
            })?;
            bytes = bytes.saturating_add(metadata.len());
            if bytes > MAX_FLEET_SOURCE_BYTES {
                return Err(FleetError::LimitExceeded {
                    resource: "aggregate source bytes",
                    maximum: usize::try_from(MAX_FLEET_SOURCE_BYTES).unwrap_or(usize::MAX),
                });
            }
        }
    }
    Ok(())
}

fn reject_embedded_policy(config: &Config, path: &Path) -> Result<(), FleetError> {
    if config.organization.is_active() {
        return Err(FleetError::OrganizationPolicyInLayer {
            file: path.display().to_string(),
        });
    }
    Ok(())
}

fn setting_fields_from_source(source: &str) -> BTreeSet<String> {
    toml::from_str::<toml::Value>(source)
        .ok()
        .and_then(|document| {
            document
                .get("settings")
                .and_then(toml::Value::as_table)
                .cloned()
        })
        .map(|settings| settings.keys().cloned().collect())
        .unwrap_or_default()
}

fn setting_fields_from_non_defaults(settings: &crate::Settings) -> BTreeSet<String> {
    let defaults = crate::Settings::default();
    let mut fields = BTreeSet::new();
    macro_rules! changed { ($($field:ident),+ $(,)?) => {
        // Names every setting, so a new one left out here does not compile.
        let crate::Settings { $($field: _),+ } = settings;
        $({
        if settings.$field != defaults.$field { fields.insert(stringify!($field).to_owned()); }
    })+}; }
    changed!(
        max_buffer_chars,
        undo_chord,
        font_scale,
        libei_token_persistence,
        fcitx5_direct_commit,
        template_env,
        allow_clipboard,
        clipboard_mode,
        usage_stats,
        compatibility_mode,
        keystroke_max_chars,
        ibus_commit_max_chars,
        terminal_apps,
        raw_capture_apps,
        raw_capture_fallback_enabled,
        terminal_paste,
        terminal_paste_allow_clipboard_loss,
        terminal_paste_allow_multiline_typing,
        terminal_paste_selection,
        refusal_notifications,
        ibus_terminal_preedit,
        ibus_preedit_without_surrounding,
        disabled_groups,
    );
    fields
}

fn settings_rank(provenance: &Provenance) -> u8 {
    match provenance.layer.as_str() {
        "base" | "user" => 3,
        "organization" => 2,
        layer if layer.starts_with("pack:") => 1,
        _ => 2,
    }
}

#[derive(Debug, Clone)]
struct EffectiveSetting<T> {
    value: T,
    source: Provenance,
    explicitly_configured: bool,
}

fn resolve_effective_setting<T: Clone>(
    candidates: &[SettingCandidate],
    policy: &OrganizationPolicy,
    field: &str,
    default: T,
    eligible: impl Fn(&SettingCandidate) -> bool,
    value: impl Fn(&crate::Settings) -> T,
) -> EffectiveSetting<T> {
    let selected = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            candidate.fields.contains(field)
                && settings_source_allowed(&candidate.provenance, policy)
                && eligible(candidate)
        })
        .max_by_key(|(index, candidate)| (settings_rank(&candidate.provenance), *index));
    match selected {
        Some((_, candidate)) => EffectiveSetting {
            value: value(&candidate.settings),
            source: candidate.provenance.clone(),
            explicitly_configured: true,
        },
        None => EffectiveSetting {
            value: default,
            source: Provenance {
                file: "built-in defaults".into(),
                layer: "default".into(),
            },
            explicitly_configured: false,
        },
    }
}

fn resolve_setting_candidates(
    candidates: &[SettingCandidate],
    policy: &OrganizationPolicy,
) -> (crate::Settings, BTreeMap<String, Provenance>) {
    let mut settings = crate::Settings::default();
    let mut sources = BTreeMap::new();
    macro_rules! resolve_field {
        ($field:ident, $eligible:expr) => {{
            let effective = resolve_effective_setting(
                candidates,
                policy,
                stringify!($field),
                settings.$field.clone(),
                $eligible,
                |candidate: &crate::Settings| candidate.$field.clone(),
            );
            settings.$field = effective.value;
            if effective.explicitly_configured {
                sources.insert(stringify!($field).to_owned(), effective.source);
            }
        }};
    }
    let all_sources = |_: &SettingCandidate| true;
    resolve_field!(max_buffer_chars, all_sources);
    resolve_field!(undo_chord, all_sources);
    resolve_field!(font_scale, all_sources);
    resolve_field!(libei_token_persistence, all_sources);
    resolve_field!(fcitx5_direct_commit, all_sources);
    // A permission, resolved by precedence like every other setting: the
    // highest layer that sets it decides. Combining the layers' lists let
    // an installed pack widen what a user (or organization) had narrowed,
    // even an explicit `template_env = []`, and granted the pack's names to
    // every snippet. A layer's snippet that needs a name the winning list
    // does not grant fails closed; `pack install` refuses such a pack
    // before activating it.
    resolve_field!(template_env, all_sources);
    resolve_field!(allow_clipboard, all_sources);
    resolve_field!(clipboard_mode, all_sources);
    resolve_field!(usage_stats, all_sources);
    resolve_field!(compatibility_mode, |candidate: &SettingCandidate| {
        matches!(
            candidate.provenance.layer.as_str(),
            "base" | "user" | "organization"
        )
    });
    resolve_field!(keystroke_max_chars, all_sources);
    resolve_field!(ibus_commit_max_chars, all_sources);
    resolve_field!(terminal_apps, all_sources);
    // A signed content pack cannot opt a machine into globally observed
    // raw-keyboard matching or redirect applications to it.
    let non_pack_sources =
        |candidate: &SettingCandidate| !candidate.provenance.layer.starts_with("pack:");
    resolve_field!(raw_capture_apps, non_pack_sources);
    resolve_field!(raw_capture_fallback_enabled, non_pack_sources);
    resolve_field!(terminal_paste, non_pack_sources);
    resolve_field!(terminal_paste_allow_clipboard_loss, non_pack_sources);
    resolve_field!(terminal_paste_allow_multiline_typing, non_pack_sources);
    resolve_field!(terminal_paste_selection, non_pack_sources);
    resolve_field!(refusal_notifications, all_sources);
    resolve_field!(ibus_terminal_preedit, non_pack_sources);
    resolve_field!(ibus_preedit_without_surrounding, non_pack_sources);
    // Which groups are on is the user's choice; a pack cannot switch off
    // another layer's snippets.
    resolve_field!(disabled_groups, non_pack_sources);

    for field in [
        "max_buffer_chars",
        "undo_chord",
        "font_scale",
        "libei_token_persistence",
        "fcitx5_direct_commit",
        "template_env",
        "allow_clipboard",
        "clipboard_mode",
        "usage_stats",
        "compatibility_mode",
        "keystroke_max_chars",
        "ibus_commit_max_chars",
        "terminal_apps",
        "raw_capture_apps",
        "raw_capture_fallback_enabled",
        "terminal_paste",
        "terminal_paste_allow_clipboard_loss",
        "terminal_paste_allow_multiline_typing",
        "terminal_paste_selection",
        "refusal_notifications",
        "ibus_terminal_preedit",
        "ibus_preedit_without_surrounding",
        "disabled_groups",
    ] {
        sources
            .entry(field.to_owned())
            .or_insert_with(|| Provenance {
                file: "built-in defaults".into(),
                layer: "default".into(),
            });
    }
    (settings, sources)
}

pub(super) fn require_root_owned(path: &Path, metadata: &fs::Metadata) -> Result<(), FleetError> {
    if metadata.uid() != 0 {
        return Err(FleetError::OrganizationPathNotRootOwned {
            path: path.display().to_string(),
            uid: metadata.uid(),
        });
    }
    Ok(())
}

/// Metadata about where a snippet originated.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Provenance {
    /// File path relative to layer root
    pub file: String,
    /// Layer source (e.g., "organization", "user", "pack:sre-core")
    pub layer: String,
}

/// A configuration layer directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    Organization = 1,
    User = 2,
    Pack = 3,
}

/// The user layer is the `snippets.d` next to the configuration file, the
/// directory `wayexpand sync` tracks and `Config::layer_files` validates.
/// Hard-coding `~/.config` left a configuration under `XDG_CONFIG_HOME`
/// with synchronized layers the daemon never loaded.
fn user_layer_dir(config: &Path) -> Option<PathBuf> {
    config
        .parent()
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("snippets.d"))
}

impl Layer {
    pub fn name(self) -> &'static str {
        match self {
            Layer::Organization => "organization",
            Layer::User => "user",
            Layer::Pack => "pack",
        }
    }

    /// Default directory for this layer
    pub fn default_dir(self) -> Option<PathBuf> {
        match self {
            Layer::Organization => Some(PathBuf::from("/etc/wayexpand/snippets.d")),
            Layer::User => user_layer_dir(&crate::default_config_path()),
            Layer::Pack => {
                if let Ok(data_home) = std::env::var("XDG_DATA_HOME") {
                    let path = PathBuf::from(data_home);
                    if path.is_absolute() {
                        return Some(path.join("wayexpand/packs"));
                    }
                }
                if let Ok(home) = std::env::var("HOME") {
                    Some(PathBuf::from(home).join(".local/share/wayexpand/packs"))
                } else {
                    None
                }
            }
        }
    }
}

/// Result of merging multiple configuration layers with provenance tracking.
#[derive(Debug, Clone)]
pub struct FleetConfig {
    /// Merged configuration
    pub config: Config,
    /// Provenance for each expansion (by trigger name)
    pub expansions_source: HashMap<String, Provenance>,
    /// Provenance for each hotkey (by chord)
    pub hotkeys_source: HashMap<String, Provenance>,
    /// Settings candidates in layer order, retaining provenance for policy
    /// filtering and compatibility with existing fleet diagnostics.
    pub settings_sources: Vec<(crate::Settings, Provenance)>,
    /// Source selected for each effective setting, for fleet diagnostics.
    pub effective_settings_sources: BTreeMap<String, Provenance>,
    /// Explicit field assignments, retained so fleet settings can be merged
    /// by category without treating serde defaults as user choices.
    setting_candidates: Vec<SettingCandidate>,
    /// Merge statistics
    pub stats: MergeStats,
    /// Administrator policy violations discovered while merging pack sources.
    pub policy_violations: Vec<String>,
    /// Directory each loaded pack came from, by pack name, so signatures are
    /// checked against exactly what was loaded.
    pub pack_directories: BTreeMap<String, PathBuf>,
}

#[derive(Debug, Clone)]
struct SettingCandidate {
    settings: crate::Settings,
    provenance: Provenance,
    fields: BTreeSet<String>,
}

/// Statistics about the merge operation.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MergeStats {
    pub total_files_loaded: usize,
    pub total_expansions: usize,
    pub total_hotkeys: usize,
    pub layers_applied: Vec<String>,
}

impl FleetConfig {
    /// Load and merge configuration from standard fleet layers.
    ///
    /// Loads from /etc/wayexpand/snippets.d (organization),
    /// the `snippets.d` next to the default configuration (user), and
    /// ~/.local/share/wayexpand/packs (curated packs).
    /// Falls back gracefully if layers don't exist.
    pub fn load_standard() -> Result<Self, FleetError> {
        Self::load_standard_with_policy(&OrganizationPolicy::default())
    }

    fn load_standard_with_policy(policy: &OrganizationPolicy) -> Result<Self, FleetError> {
        let mut budget = DiscoveryBudget::default();
        let sources = standard_layer_dirs_with_budget(&mut budget)?;
        Self::load_sources_with_budget(sources, policy, None, budget, LibraryLoadMode::Inspect)
    }

    fn load_sources_with_budget(
        sources: Vec<(PathBuf, String)>,
        policy: &OrganizationPolicy,
        base_source_bytes: Option<u64>,
        mut discovery_budget: DiscoveryBudget,
        mode: LibraryLoadMode,
    ) -> Result<Self, FleetError> {
        preflight_sources_with_budget(&sources, policy, base_source_bytes, &mut discovery_budget)?;
        let mut load_budget = if base_source_bytes.is_some() {
            DiscoveryBudget::with_base_file()
        } else {
            DiscoveryBudget::default()
        };
        let mut merger = ConfigMerger::new();
        merger.read_only = !mode.persists_ids();
        let mut pack_directories = BTreeMap::new();
        let mut policy_violations = Vec::new();
        for (dir, layer_name) in sources {
            let Some(name) = layer_name.strip_prefix("pack:") else {
                merger.load_layer_named(dir, layer_name, &mut load_budget)?;
                continue;
            };
            let name = name.to_owned();
            pack_directories.insert(name.clone(), dir.clone());
            let allowed = policy.pack_allowed(&name);
            if !allowed {
                policy_violations.push(format!(
                    "pack '{name}' is not in allowed_packs: {:?}",
                    policy.allowed_packs
                ));
                if policy.safe_mode {
                    continue;
                }
            }

            if policy.safe_mode && policy.require_signed_packs && allowed {
                match crate::pack::load_signed_pack(
                    &dir,
                    &name,
                    Path::new(&policy.pack_signers_file),
                ) {
                    Ok(configs) => merger.load_snapshot_pack(configs, &dir, &name)?,
                    Err(error) => {
                        policy_violations.push(format!(
                            "pack '{name}' is not signed by a trusted signer: {error}"
                        ));
                        continue;
                    }
                }
            } else {
                merger.load_layer_named(dir.clone(), layer_name, &mut load_budget)?;
                if policy.require_signed_packs {
                    if let Err(error) =
                        crate::verify_pack_signature(&dir, Path::new(&policy.pack_signers_file))
                    {
                        policy_violations.push(format!(
                            "pack '{name}' is not signed by a trusted signer: {error}"
                        ));
                    }
                }
            }
        }
        let mut fleet = merger.merge()?;
        fleet.pack_directories = pack_directories;
        fleet.policy_violations = policy_violations;
        Ok(fleet)
    }

    /// Return the configuration files resolved by the standard fleet loader.
    /// Reload watchers use this list so nested pack sources are covered too.
    pub fn standard_source_files() -> Result<Vec<PathBuf>, FleetError> {
        Self::standard_source_files_for_policy(&OrganizationPolicy::default())
    }

    /// Return standard fleet files plus trust material used by `policy`.
    /// The policy is loaded at service startup; hashing its effective value
    /// into the generation signature detects in-process policy revisions,
    /// while the signer file itself remains live-reloadable.
    pub fn standard_source_files_for_policy(
        policy: &OrganizationPolicy,
    ) -> Result<Vec<PathBuf>, FleetError> {
        let mut budget = DiscoveryBudget::default();
        let mut files = Vec::new();
        for (dir, layer_name) in standard_layer_dirs_with_budget(&mut budget)? {
            if layer_name.starts_with("pack:") {
                files.extend(discover_pack_source_files(&dir, &mut budget)?);
            } else {
                files.extend(discover_layer_files(
                    &dir,
                    layer_name == Layer::Organization.name(),
                    &mut budget,
                )?);
            }
        }
        if policy.require_signed_packs {
            budget.record_file()?;
            files.push(PathBuf::from(&policy.pack_signers_file));
        }
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// A metadata-only signature of the files the standard fleet loader reads.
    /// It changes when a layer file is added, removed, replaced or edited, and
    /// never reads file contents, so it is cheap enough to poll.
    pub fn standard_source_signature() -> u64 {
        Self::standard_source_signature_for_policy(&OrganizationPolicy::default())
    }

    /// Metadata signature of fleet content, signer trust, and the effective
    /// startup policy. Policy-file edits still require a service restart, but
    /// signer-file edits invalidate active signed packs on the next reload.
    pub fn standard_source_signature_for_policy(policy: &OrganizationPolicy) -> u64 {
        match Self::standard_source_files_for_policy(policy) {
            Ok(paths) => {
                let mut hasher = DefaultHasher::new();
                Self::source_metadata_signature(paths).hash(&mut hasher);
                toml::to_string(policy)
                    .unwrap_or_default()
                    .hash(&mut hasher);
                // Metadata cannot tell apart two same-length writes within
                // one coarse filesystem timestamp tick. The signer list is
                // small trust material, so a revocation must never hide
                // behind that: include its content.
                if policy.require_signed_packs {
                    signer_file_content(Path::new(&policy.pack_signers_file)).hash(&mut hasher);
                }
                hasher.finish()
            }
            Err(error) => {
                // Discovery can fail before it returns the file list (for
                // example, when a directory temporarily becomes unreadable).
                // Keep polling meaningful in that state: include the known
                // layer roots and signer file so creation, removal, or
                // replacement of those trust boundaries invalidates the
                // failed generation instead of pinning an error-only hash.
                let roots: Vec<_> = [Layer::Organization, Layer::User, Layer::Pack]
                    .into_iter()
                    .filter_map(Layer::default_dir)
                    .collect();
                let mut fallback = best_effort_failure_paths(roots);
                // Trust material is never sampled under the general source
                // budget: a large snippet tree cannot evict signer and pack
                // authentication metadata from the fallback signature.
                if policy.require_signed_packs {
                    fallback
                        .paths
                        .push(PathBuf::from(&policy.pack_signers_file));
                }
                let trust = best_effort_pack_trust_paths();
                fallback.paths.extend(trust.paths);
                fallback.truncated |= trust.truncated;
                Self::failed_discovery_signature(
                    &error.to_string(),
                    policy,
                    fallback.paths,
                    fallback.truncated,
                )
            }
        }
    }

    /// Metadata signature of the `snippets.d` beside a library in
    /// `directory`, which [`Self::validate_library`] reads for any library,
    /// whether or not the standard layers are served with it.
    pub fn adjacent_source_signature(directory: impl AsRef<Path>) -> u64 {
        let layer = directory.as_ref().join("snippets.d");
        match discover_layer_files(&layer, false, &mut DiscoveryBudget::default()) {
            Ok(mut paths) => {
                paths.push(layer);
                Self::source_metadata_signature(paths)
            }
            Err(error) => {
                let fallback = best_effort_failure_paths([layer]);
                Self::failed_discovery_signature(
                    &error.to_string(),
                    &OrganizationPolicy::default(),
                    fallback.paths,
                    fallback.truncated,
                )
            }
        }
    }

    fn failed_discovery_signature(
        error: &str,
        policy: &OrganizationPolicy,
        paths: impl IntoIterator<Item = PathBuf>,
        truncated: bool,
    ) -> u64 {
        let mut hasher = DefaultHasher::new();
        error.hash(&mut hasher);
        toml::to_string(policy)
            .unwrap_or_default()
            .hash(&mut hasher);
        Self::source_metadata_signature(paths).hash(&mut hasher);
        truncated.hash(&mut hasher);
        hasher.finish()
    }

    /// Metadata-only signature of `paths`, independent of their order.
    pub fn source_metadata_signature(paths: impl IntoIterator<Item = PathBuf>) -> u64 {
        let mut hasher = DefaultHasher::new();
        let mut paths: Vec<_> = paths.into_iter().collect();
        paths.sort();
        for path in paths {
            path.hash(&mut hasher);
            match fs::metadata(&path) {
                Ok(metadata) => {
                    b"present".hash(&mut hasher);
                    let changed = (metadata.ctime(), metadata.ctime_nsec());
                    hash_source_metadata(&metadata, changed, &mut hasher);
                }
                Err(error) => {
                    b"unreadable".hash(&mut hasher);
                    error.kind().hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }

    /// Return the standard fleet roots so long-running services can watch for
    /// additions as well as edits to files already present in those roots.
    pub fn standard_source_directories() -> Vec<PathBuf> {
        [Layer::Organization, Layer::User, Layer::Pack]
            .into_iter()
            .filter_map(Layer::default_dir)
            .collect()
    }

    /// Load the standard fleet layers on top of the user's primary config.
    ///
    /// The primary config remains the lowest-priority layer so enabling fleet
    /// configuration does not make existing personal snippets disappear.
    ///
    /// **Policy enforcement:** If organization policy restricts allowed_packs,
    /// pack-sourced expansions not in the allowed list are filtered out.
    pub fn load_standard_with_base(base: Config) -> Result<Self, FleetError> {
        Self::load_standard_with_base_and_policy(
            base,
            &OrganizationPolicy::default(),
            LibraryLoadMode::Inspect,
        )
    }

    /// Load fleet layers while applying the administrator-owned policy.
    pub fn load_standard_with_base_and_policy(
        base: Config,
        policy: &OrganizationPolicy,
        mode: LibraryLoadMode,
    ) -> Result<Self, FleetError> {
        let fields = setting_fields_from_non_defaults(&base.settings);
        Self::load_standard_with_base_fields_and_policy(base, fields, policy, Some(0), mode)
    }

    /// Load fleet layers using the exact primary-config setting keys. This
    /// allows an explicit user choice of a serde default to override a pack
    /// recommendation too.
    pub fn load_standard_with_base_source_and_policy(
        base: Config,
        base_source: &str,
        policy: &OrganizationPolicy,
        mode: LibraryLoadMode,
    ) -> Result<Self, FleetError> {
        let fields = setting_fields_from_source(base_source);
        Self::load_standard_with_base_fields_and_policy(
            base,
            fields,
            policy,
            Some(base_source.len() as u64),
            mode,
        )
    }

    /// Load the standard layered library exactly as
    /// [`Self::load_standard_with_base_source_and_policy`] does (same layers,
    /// merge rules, policy and setting provenance), with some layers taken
    /// from a candidate instead of what is installed.
    ///
    /// This is how a mutation validates the effective library it would
    /// produce *before* publishing it, so an invalid result is never visible
    /// to the daemon or the IBus engine: a pack install stages the pack, a
    /// library sync stages the incoming tree. It never writes: `mode` is
    /// [`LibraryLoadMode::Inspect`] or [`LibraryLoadMode::ValidateCandidate`];
    /// [`LibraryLoadMode::Activate`] is refused as an inspection.
    pub fn load_standard_candidate(
        base: Config,
        base_source: &str,
        policy: &OrganizationPolicy,
        candidate: &CandidateLayers<'_>,
        mode: LibraryLoadMode,
    ) -> Result<Self, FleetError> {
        let mode = if mode.persists_ids() {
            LibraryLoadMode::ValidateCandidate
        } else {
            mode
        };
        let fields = setting_fields_from_source(base_source);
        Self::load_standard_with_edited_sources(
            base,
            fields,
            policy,
            Some(base_source.len() as u64),
            |sources| candidate.apply(sources),
            mode,
        )
    }

    fn load_standard_with_base_fields_and_policy(
        base: Config,
        base_fields: BTreeSet<String>,
        policy: &OrganizationPolicy,
        base_source_bytes: Option<u64>,
        mode: LibraryLoadMode,
    ) -> Result<Self, FleetError> {
        Self::load_standard_with_edited_sources(
            base,
            base_fields,
            policy,
            base_source_bytes,
            |_| {},
            mode,
        )
    }

    fn load_standard_with_edited_sources(
        base: Config,
        base_fields: BTreeSet<String>,
        policy: &OrganizationPolicy,
        base_source_bytes: Option<u64>,
        edit_sources: impl FnOnce(&mut Vec<(PathBuf, String)>),
        mode: LibraryLoadMode,
    ) -> Result<Self, FleetError> {
        let mut budget = if base_source_bytes.is_some() {
            DiscoveryBudget::with_base_file()
        } else {
            DiscoveryBudget::default()
        };
        let mut sources = standard_layer_dirs_with_budget(&mut budget)?;
        edit_sources(&mut sources);
        let fleet =
            Self::load_sources_with_budget(sources, policy, base_source_bytes, budget, mode)?;
        let mut merged = Self::apply_base_and_policy_with_fields(fleet, base, base_fields, policy)?;
        merged
            .config
            .apply_administrator_policy(policy)
            .map_err(FleetError::Config)?;
        Ok(merged)
    }

    /// Validate the portable library represented by the primary config and
    /// its adjacent `snippets.d` directory. This excludes machine-local
    /// organization layers and installed packs, while using the same merge
    /// rules as the daemon's fleet loader.
    pub fn validate_library(base: Config, directory: impl AsRef<Path>) -> Result<(), FleetError> {
        let sources = vec![(directory.as_ref().join("snippets.d"), "user".to_owned())];
        preflight_sources(&sources, &OrganizationPolicy::default(), Some(0))?;
        let mut merger = ConfigMerger::new();
        let mut load_budget = DiscoveryBudget::with_base_file();
        merger.read_only = true;
        merger.add_config(
            base,
            Provenance {
                file: "expansions.toml".into(),
                layer: "base".into(),
            },
        )?;
        merger.load_layer_named(
            directory.as_ref().join("snippets.d"),
            Layer::User.name().into(),
            &mut load_budget,
        )?;
        merger.merge().map(|_| ())
    }

    #[cfg(test)]
    fn apply_base_and_policy(
        fleet: Self,
        base: Config,
        policy: &OrganizationPolicy,
    ) -> Result<Self, FleetError> {
        let base_fields = setting_fields_from_non_defaults(&base.settings);
        Self::apply_base_and_policy_with_fields(fleet, base, base_fields, policy)
    }

    fn apply_base_and_policy_with_fields(
        mut fleet: Self,
        base: Config,
        base_fields: BTreeSet<String>,
        policy: &OrganizationPolicy,
    ) -> Result<Self, FleetError> {
        // `ConfigMerger` intentionally carries snippets, hotkeys, and settings
        // only. Keep the primary file's user-owned policy separately so the
        // merge cannot silently erase it; the administrator policy is applied
        // by the caller after this base policy is restored.
        let base_organization_policy = base.organization.clone();
        let mut setting_candidates = fleet.setting_candidates.clone();
        // In safe mode, pack settings are admitted only by the policy-aware
        // loader, which authenticates a complete immutable pack snapshot
        // before adding it. Also retain this allowlist filter for callers that
        // construct a FleetConfig through the lower-level test/library APIs.
        if policy.safe_mode {
            setting_candidates.retain(|candidate| {
                !candidate.provenance.layer.starts_with("pack:")
                    || policy.pack_allowed(pack_name(&candidate.provenance))
            });
        }
        let base_provenance = Provenance {
            file: "expansions.toml".into(),
            layer: "base".into(),
        };
        if !base_fields.is_empty() {
            setting_candidates.push(SettingCandidate {
                settings: base.settings.clone(),
                provenance: base_provenance,
                fields: base_fields,
            });
        }
        let (fleet_settings, effective_settings_sources) =
            resolve_setting_candidates(&setting_candidates, policy);
        let pack_permitted = |name: &str| policy.pack_allowed(name);

        let disallowed_packs: BTreeSet<_> = fleet
            .expansions_source
            .values()
            .chain(fleet.hotkeys_source.values())
            .chain(
                fleet
                    .settings_sources
                    .iter()
                    .map(|(_, provenance)| provenance),
            )
            .filter(|provenance| provenance.layer.starts_with("pack:"))
            .map(pack_name)
            .filter(|name| !policy.pack_allowed(name))
            .collect();
        fleet
            .policy_violations
            .extend(disallowed_packs.into_iter().map(|name| {
                format!(
                    "pack '{name}' is not in allowed_packs: {:?}",
                    policy.allowed_packs
                )
            }));

        // Enforce the same audited decision only when safe mode is enabled.
        if !policy.allowed_packs.is_empty() && policy.safe_mode {
            fleet.config.expansion.retain(|expansion| {
                if let Some(prov) = fleet.expansions_source.get(&expansion.trigger) {
                    // Keep organization and user layers, filter packs
                    prov.layer == "organization"
                        || prov.layer == "user"
                        || (prov.layer.starts_with("pack:") && pack_permitted(pack_name(prov)))
                } else {
                    true
                }
            });
            fleet.config.hotkey.retain(|hotkey| {
                if let Some(prov) = fleet.hotkeys_source.get(&hotkey.chord) {
                    prov.layer == "organization"
                        || prov.layer == "user"
                        || (prov.layer.starts_with("pack:") && pack_permitted(pack_name(prov)))
                } else {
                    true
                }
            });
        }

        // Compose the base and filtered fleet entries through the same merger
        // used by portable-library validation. This preserves stable-ID layer
        // updates instead of appending duplicate IDs and then rejecting them
        // during Config::validate().
        // Validate against the settings every layer resolved to (which
        // include the primary file's explicit choices), not the base file's
        // alone: a pack's `allow_clipboard` that no higher layer overrides
        // otherwise made its `{{clipboard}}` snippets invalid, and the
        // whole library failed to load.
        let mut base = base;
        base.settings = fleet_settings.clone();
        let mut merger = ConfigMerger::new();
        merger.add_config(
            base,
            Provenance {
                file: "expansions.toml".into(),
                layer: "base".into(),
            },
        )?;
        for expansion in std::mem::take(&mut fleet.config.expansion) {
            let provenance = fleet
                .expansions_source
                .get(&expansion.trigger)
                .cloned()
                .unwrap_or_else(|| Provenance {
                    file: "fleet layer".into(),
                    layer: "user".into(),
                });
            merger.add_expansion(expansion, provenance)?;
        }
        for hotkey in std::mem::take(&mut fleet.config.hotkey) {
            let provenance = fleet
                .hotkeys_source
                .get(&hotkey.chord)
                .cloned()
                .unwrap_or_else(|| Provenance {
                    file: "fleet layer".into(),
                    layer: "user".into(),
                });
            if merger.hotkeys.contains_key(&hotkey.chord) {
                let existing = &merger.hotkeys[&hotkey.chord].1;
                return Err(FleetError::DuplicateHotkey {
                    chord: hotkey.chord.clone(),
                    message: format!(
                        "hotkey chord '{}' in {} conflicts with existing definition",
                        hotkey.chord, provenance.file
                    ),
                    existing_file: existing.file.clone(),
                });
            }
            merger
                .hotkeys
                .insert(hotkey.chord.clone(), (hotkey, provenance));
        }
        let mut merged = merger.merge()?;
        merged.config.settings = fleet_settings;
        merged.config.organization = base_organization_policy;
        fleet.config = merged.config;
        fleet.effective_settings_sources = effective_settings_sources;
        // These fields are reported alongside the active arrays by the CLI;
        // recompute them after policy filtering and base-layer composition so
        // status output cannot describe entries that are no longer active.
        fleet.stats.total_expansions = fleet.config.expansion.len();
        fleet.stats.total_hotkeys = fleet.config.hotkey.len();
        // The primary configuration is always one loaded source file, even
        // when it contains only settings or is intentionally empty.
        fleet.stats.total_files_loaded += 1;
        fleet
            .stats
            .layers_applied
            .insert(0, "base (primary config)".to_string());
        Ok(fleet)
    }

    /// Load and merge from custom layer directories.
    pub fn load_layers(layers: Vec<(Layer, PathBuf)>) -> Result<Self, FleetError> {
        let sources = layers
            .iter()
            .map(|(layer, path)| {
                (
                    path.clone(),
                    match layer {
                        Layer::Organization => "organization",
                        Layer::User => "user",
                        Layer::Pack => "pack:root",
                    }
                    .to_owned(),
                )
            })
            .collect::<Vec<_>>();
        preflight_sources(&sources, &OrganizationPolicy::default(), None)?;
        let mut merger = ConfigMerger::new();
        let mut load_budget = DiscoveryBudget::default();
        for (layer, path) in layers {
            merger.load_layer(path, layer, &mut load_budget)?;
        }
        merger.merge()
    }

    /// Get all unique triggers across all layers
    pub fn all_triggers(&self) -> Vec<&str> {
        self.config
            .expansion
            .iter()
            .map(|e| e.trigger.as_str())
            .collect()
    }

    /// Get provenance for a trigger (where it came from)
    pub fn trigger_source(&self, trigger: &str) -> Option<&Provenance> {
        self.expansions_source.get(trigger)
    }
}

/// Collect a bounded metadata snapshot when normal discovery fails partway
/// through. This is intentionally best-effort: its purpose is to notice
/// changes that can repair or alter the failed generation, not admit content.
struct FailurePathSnapshot {
    paths: Vec<PathBuf>,
    truncated: bool,
}

/// Largest signer file whose content is hashed into the policy signature. A
/// larger one is still covered by its metadata.
const MAX_SIGNER_FILE_SIGNATURE_BYTES: u64 = 1024 * 1024;

/// The pack signer file's bytes for the fleet signature, or `None` when it
/// is missing, unreadable, or too large to read on every poll.
fn signer_file_content(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_SIGNER_FILE_SIGNATURE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_SIGNER_FILE_SIGNATURE_BYTES).then_some(bytes)
}

fn best_effort_failure_paths(roots: impl IntoIterator<Item = PathBuf>) -> FailurePathSnapshot {
    use crate::limits::MAX_FLEET_FILES;
    best_effort_failure_paths_with_limit(roots, MAX_FLEET_FILES)
}

fn best_effort_failure_paths_with_limit(
    roots: impl IntoIterator<Item = PathBuf>,
    maximum_entries: usize,
) -> FailurePathSnapshot {
    use crate::limits::MAX_FLEET_DIRECTORY_DEPTH;
    use std::collections::VecDeque;

    let mut paths = Vec::new();
    let mut roots: Vec<_> = roots.into_iter().collect();
    roots.sort();
    let mut pending: VecDeque<_> = roots.into_iter().map(|path| (path, 0usize)).collect();
    // Count every iterator item against the global effort budget, including
    // failed directory-entry lookups. Counting only successful entries would
    // let repeated entry errors reset the allowance for each directory.
    let mut enumerated = 0usize;
    let mut truncated = false;
    while let Some((directory, depth)) = pending.pop_front() {
        let Ok(metadata) = fs::symlink_metadata(&directory) else {
            paths.push(directory);
            continue;
        };
        paths.push(directory.clone());
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            continue;
        }
        if depth >= MAX_FLEET_DIRECTORY_DEPTH {
            continue;
        }
        let remaining = maximum_entries.saturating_sub(enumerated);
        if remaining == 0 {
            truncated = true;
            break;
        }
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        // Limit iterator advancement itself, not only retained memory. If
        // another entry exists beyond the budget, mark this snapshot partial;
        // periodic generation checks will retry discovery later.
        let (mut selected, inspected, over_budget) =
            collect_entries_with_effort_budget(entries, remaining);
        enumerated += inspected;
        truncated |= over_budget;
        selected.sort_by_key(|entry| entry.file_name());
        for entry in selected {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                paths.push(path);
                continue;
            };
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                pending.push_back((path.clone(), depth + 1));
            }
            paths.push(path);
        }
    }
    FailurePathSnapshot { paths, truncated }
}

fn collect_entries_with_effort_budget<T>(
    entries: impl IntoIterator<Item = std::io::Result<T>>,
    maximum_effort: usize,
) -> (Vec<T>, usize, bool) {
    let mut selected = Vec::with_capacity(maximum_effort.min(256));
    let mut inspected = 0usize;
    let mut over_budget = false;
    for entry in entries.into_iter().take(maximum_effort.saturating_add(1)) {
        if inspected == maximum_effort {
            over_budget = true;
            break;
        }
        inspected += 1;
        if let Ok(entry) = entry {
            selected.push(entry);
        }
    }
    (selected, inspected, over_budget)
}

/// Collect manifest and signature metadata separately from the general file
/// traversal. Pack-root enumeration has an independent effort cap. If it is
/// reached, the returned snapshot is marked partial so failed-generation retry
/// logic can reconsider it; signer material itself is added directly by the
/// caller and never consumes this budget.
fn best_effort_pack_trust_paths() -> FailurePathSnapshot {
    let Some(root) = Layer::Pack.default_dir() else {
        return FailurePathSnapshot {
            paths: Vec::new(),
            truncated: false,
        };
    };
    best_effort_pack_trust_paths_at(&root)
}

fn best_effort_pack_trust_paths_at(root: &Path) -> FailurePathSnapshot {
    use crate::limits::MAX_FLEET_PACKS;
    use std::collections::BTreeSet;

    let mut paths = Vec::new();
    let mut pack_dirs = BTreeSet::new();
    let mut truncated = false;
    if fs::symlink_metadata(root)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
    {
        pack_dirs.insert(root.to_path_buf());
        // Always include the root pack's own trust metadata directly.
        paths.push(root.join(crate::pack::MANIFEST_FILE));
        paths.push(root.join(crate::pack::SIGNATURE_FILE));
        if let Ok(entries) = fs::read_dir(root) {
            for (index, entry) in entries.take(MAX_FLEET_PACKS.saturating_add(1)).enumerate() {
                if index >= MAX_FLEET_PACKS {
                    truncated = true;
                    break;
                }
                let Ok(entry) = entry else { continue };
                let path = entry.path();
                if fs::symlink_metadata(&path)
                    .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
                {
                    pack_dirs.insert(path);
                    while pack_dirs.len() > MAX_FLEET_PACKS {
                        if let Some(last) = pack_dirs.iter().next_back().cloned() {
                            pack_dirs.remove(&last);
                        }
                    }
                }
            }
        }
    }
    for directory in pack_dirs {
        paths.push(directory.join(crate::pack::MANIFEST_FILE));
        paths.push(directory.join(crate::pack::SIGNATURE_FILE));
    }
    FailurePathSnapshot { paths, truncated }
}

/// Merges configuration from multiple layers with duplicate detection.
///
/// Implements fleet precedence: stable-ID expansion updates and duplicate
/// triggers with different IDs are handled explicitly; hotkey duplicates fail
/// closed, while settings merge per field by source category.
///
/// Duplicate detection across all loaded layers ensures configuration safety:
/// accidental trigger collisions are caught early rather than silently masked
/// by load order. This is intentional and trusted behavior for enterprise fleets.
struct ConfigMerger {
    // Individual items keyed by trigger/chord for duplicate detection.
    // Stores (item, provenance) to report exact source on conflict.
    expansions: BTreeMap<String, (crate::ExpansionConfig, Provenance)>,
    expansion_ids: HashMap<String, String>,
    hotkeys: BTreeMap<String, (crate::HotkeyConfig, Provenance)>,
    settings: Vec<SettingCandidate>,
    expansion_candidates: usize,
    hotkey_candidates: usize,
    stats: MergeStats,
    /// Load layers without persisting legacy-ID migration. Only an
    /// [`LibraryLoadMode::Activate`] load clears it.
    read_only: bool,
}

/// What loading a layered library may do to the files it reads
/// (WX-1229-03). Legacy layer files (snippets without IDs) get IDs on every
/// load; only activation writes them back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryLoadMode {
    /// Diagnostics and display (doctor, metrics, GUI summaries, the
    /// picker): never write. Legacy snippets get deterministic in-memory
    /// IDs.
    Inspect,
    /// Checking a staged or edited library before it is published: never
    /// write.
    ValidateCandidate,
    /// Serving the library (the daemon and the IBus engine): legacy IDs in
    /// writable layer files are persisted, so usage and undo stay attached
    /// to stable IDs. Root-owned layers this process cannot write keep
    /// in-memory IDs.
    Activate,
}

impl LibraryLoadMode {
    /// Whether this load may write migrated snippet IDs to layer files.
    pub fn persists_ids(self) -> bool {
        matches!(self, Self::Activate)
    }
}

impl ConfigMerger {
    fn new() -> Self {
        Self {
            expansions: BTreeMap::new(),
            expansion_ids: HashMap::new(),
            hotkeys: BTreeMap::new(),
            settings: Vec::new(),
            expansion_candidates: 0,
            hotkey_candidates: 0,
            stats: MergeStats::default(),
            read_only: true,
        }
    }

    fn add_expansion(
        &mut self,
        expansion: crate::ExpansionConfig,
        provenance: Provenance,
    ) -> Result<(), FleetError> {
        self.expansion_candidates = self.expansion_candidates.saturating_add(1);
        if self.expansion_candidates > MAX_FLEET_EXPANSION_CANDIDATES {
            return Err(FleetError::LimitExceeded {
                resource: "expansion candidate count",
                maximum: MAX_FLEET_EXPANSION_CANDIDATES,
            });
        }
        let previous_trigger = self.expansion_ids.get(&expansion.id).cloned();
        if let Some((_, existing_provenance)) = self.expansions.get(&expansion.trigger) {
            let same_identity = previous_trigger.as_deref() == Some(&expansion.trigger);
            if !same_identity {
                return Err(FleetError::DuplicateTrigger {
                    trigger: expansion.trigger.clone(),
                    message: format!(
                        "expansion trigger '{}' in {} conflicts with existing definition",
                        expansion.trigger, provenance.file
                    ),
                    existing_file: existing_provenance.file.clone(),
                });
            }
        }
        if let Some(previous_trigger) = previous_trigger {
            if previous_trigger != expansion.trigger {
                self.expansions.remove(&previous_trigger);
            }
        } else {
            self.stats.total_expansions += 1;
        }
        self.expansion_ids
            .insert(expansion.id.clone(), expansion.trigger.clone());
        self.expansions
            .insert(expansion.trigger.clone(), (expansion, provenance));
        Ok(())
    }

    fn add_config(&mut self, config: Config, provenance: Provenance) -> Result<(), FleetError> {
        let fields = setting_fields_from_non_defaults(&config.settings);
        self.add_config_with_settings_fields(config, provenance, fields)
    }

    fn add_config_with_settings_fields(
        &mut self,
        config: Config,
        provenance: Provenance,
        setting_fields: BTreeSet<String>,
    ) -> Result<(), FleetError> {
        for expansion in config.expansion {
            self.add_expansion(expansion, provenance.clone())?;
        }
        for hotkey in config.hotkey {
            self.hotkey_candidates = self.hotkey_candidates.saturating_add(1);
            if self.hotkey_candidates > MAX_FLEET_HOTKEY_CANDIDATES {
                return Err(FleetError::LimitExceeded {
                    resource: "hotkey candidate count",
                    maximum: MAX_FLEET_HOTKEY_CANDIDATES,
                });
            }
            if self.hotkeys.contains_key(&hotkey.chord) {
                let existing = &self.hotkeys[&hotkey.chord].1;
                return Err(FleetError::DuplicateHotkey {
                    chord: hotkey.chord.clone(),
                    message: format!(
                        "hotkey chord '{}' in {} conflicts with existing definition",
                        hotkey.chord, provenance.file
                    ),
                    existing_file: existing.file.clone(),
                });
            }
            self.hotkeys
                .insert(hotkey.chord.clone(), (hotkey, provenance.clone()));
            self.stats.total_hotkeys += 1;
        }
        if !setting_fields.is_empty() {
            self.settings.push(SettingCandidate {
                settings: config.settings,
                provenance,
                fields: setting_fields,
            });
        }
        Ok(())
    }

    fn load_layer(
        &mut self,
        dir: impl AsRef<Path>,
        layer: Layer,
        budget: &mut DiscoveryBudget,
    ) -> Result<(), FleetError> {
        self.load_layer_named(dir, layer.name().to_string(), budget)
    }

    fn load_layer_named(
        &mut self,
        dir: impl AsRef<Path>,
        layer_name: String,
        budget: &mut DiscoveryBudget,
    ) -> Result<(), FleetError> {
        let dir = dir.as_ref();

        if !dir.is_dir() {
            return Ok(()); // Layer directory doesn't exist, skip silently
        }

        let is_organization = layer_name == Layer::Organization.name();

        for path in discover_layer_files(dir, is_organization, budget)? {
            if is_organization {
                let metadata = fs::symlink_metadata(&path).map_err(|source| {
                    FleetError::Config(ConfigError::Read {
                        path: path.display().to_string(),
                        source,
                    })
                })?;
                if !metadata.is_file() || metadata.file_type().is_symlink() {
                    return Err(FleetError::Config(ConfigError::NotRegular {
                        path: path.display().to_string(),
                    }));
                }
                require_root_owned(&path, &metadata)?;
            }
            let relative = path
                .strip_prefix(dir)
                .unwrap_or(&path)
                .display()
                .to_string();
            let provenance = Provenance {
                file: relative.clone(),
                layer: layer_name.clone(),
            };

            let loaded = if self.read_only {
                Config::load_read_only(&path)
            } else {
                Config::load_versioned(&path)
            }
            .map_err(FleetError::Config)?;
            let setting_fields = setting_fields_from_source(loaded.source());
            let config = loaded.config;
            reject_embedded_policy(&config, &path)?;
            self.stats.total_files_loaded += 1;
            self.add_config_with_settings_fields(config, provenance, setting_fields)?;
        }

        self.stats
            .layers_applied
            .push(format!("{} ({})", layer_name, dir.display()));

        Ok(())
    }

    /// Add TOML configs already parsed from an authenticated pack snapshot.
    /// Source text is kept solely to preserve explicit setting assignments;
    /// the path is provenance and is never reopened here.
    fn load_snapshot_pack(
        &mut self,
        configs: Vec<(PathBuf, String, Config)>,
        pack_dir: &Path,
        name: &str,
    ) -> Result<(), FleetError> {
        let layer_name = format!("pack:{name}");
        for (path, source, config) in configs {
            let relative = path
                .strip_prefix(pack_dir)
                .unwrap_or(&path)
                .display()
                .to_string();
            let provenance = Provenance {
                file: relative,
                layer: layer_name.clone(),
            };
            let fields = setting_fields_from_source(&source);
            reject_embedded_policy(&config, &path)?;
            self.stats.total_files_loaded += 1;
            self.add_config_with_settings_fields(config, provenance, fields)?;
        }
        self.stats
            .layers_applied
            .push(format!("{layer_name} ({})", pack_dir.display()));
        Ok(())
    }

    fn merge(self) -> Result<FleetConfig, FleetError> {
        let expansions_source: HashMap<String, Provenance> = self
            .expansions
            .iter()
            .map(|(trigger, (_, prov))| (trigger.clone(), prov.clone()))
            .collect();

        let hotkeys_source: HashMap<String, Provenance> = self
            .hotkeys
            .iter()
            .map(|(chord, (_, prov))| (chord.clone(), prov.clone()))
            .collect();

        let expansion: Vec<_> = self
            .expansions
            .into_iter()
            .map(|(_, (expansion_config, _))| expansion_config)
            .collect();

        let hotkey: Vec<_> = self
            .hotkeys
            .into_iter()
            .map(|(_, (hotkey_config, _))| hotkey_config)
            .collect();

        let setting_candidates = self.settings;
        let settings_sources = setting_candidates
            .iter()
            .map(|candidate| (candidate.settings.clone(), candidate.provenance.clone()))
            .collect();
        let (settings, effective_settings_sources) =
            resolve_setting_candidates(&setting_candidates, &OrganizationPolicy::default());

        let config = Config {
            expansion,
            hotkey,
            settings,
            organization: crate::OrganizationPolicy::default(),
        };

        config.validate().map_err(FleetError::Config)?;

        Ok(FleetConfig {
            config,
            expansions_source,
            hotkeys_source,
            settings_sources,
            effective_settings_sources,
            setting_candidates,
            stats: self.stats,
            policy_violations: Vec::new(),
            pack_directories: BTreeMap::new(),
        })
    }
}

/// `changed` is the file's change time. A permission repair can share a coarse
/// clock tick with the previous change and leave that as it was, so the mode
/// and owner count themselves.
fn hash_source_metadata(metadata: &fs::Metadata, changed: (i64, i64), hasher: &mut impl Hasher) {
    metadata.file_type().is_file().hash(hasher);
    metadata.len().hash(hasher);
    metadata.modified().ok().hash(hasher);
    metadata.ino().hash(hasher);
    metadata.dev().hash(hasher);
    changed.hash(hasher);
    metadata.mode().hash(hasher);
    metadata.uid().hash(hasher);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_permission_repair_changes_the_layer_signature_within_one_clock_tick() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!(
            "wayexpand-layer-signature-{}.toml",
            std::process::id()
        ));
        fs::write(&path, "").unwrap();
        let signature = |mode| {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let mut hasher = DefaultHasher::new();
            // Every change in the same tick.
            hash_source_metadata(&fs::metadata(&path).unwrap(), (1, 0), &mut hasher);
            hasher.finish()
        };
        let insecure = signature(0o666);
        let repaired = signature(0o600);
        assert_ne!(insecure, repaired);
        assert_eq!(signature(0o666), insecure);
        assert_eq!(signature(0o600), repaired);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn failed_directory_entries_consume_the_shared_discovery_effort_budget() {
        let entries = vec![
            Err(std::io::Error::other("entry metadata failure")),
            Err(std::io::Error::other("entry metadata failure")),
            Ok("late entry"),
        ];
        let (selected, inspected, truncated) = collect_entries_with_effort_budget(entries, 2);
        assert!(selected.is_empty());
        assert_eq!(inspected, 2);
        assert!(truncated, "a third iterator result exceeds the budget");

        // The next directory receives only the remaining aggregate effort,
        // so its first entry marks the generation truncated without being
        // retained or enumerating an arbitrarily large tail.
        let (next, next_inspected, next_truncated) =
            collect_entries_with_effort_budget(vec![Ok("another")], 0);
        assert!(next.is_empty());
        assert_eq!(next_inspected, 0);
        assert!(next_truncated);
    }

    #[test]
    fn fleet_error_summary_never_echoes_a_trigger() {
        let error = FleetError::DuplicateTrigger {
            trigger: "secret-trigger".into(),
            message: "expansion trigger 'secret-trigger' in a.toml conflicts".into(),
            existing_file: "/etc/wayexpand/fleet.d/a.toml".into(),
        };
        let summary = error.safe_summary();
        assert!(
            summary.contains("/etc/wayexpand/fleet.d/a.toml"),
            "{summary}"
        );
        assert!(!summary.contains("secret"), "{summary}");
        let error = FleetError::Config(ConfigError::DuplicateTrigger {
            trigger: "secret-trigger".into(),
            first: 1,
            second: 2,
        });
        assert!(!error.safe_summary().contains("secret"));
    }

    #[test]
    fn layer_discovery_skips_special_files_named_like_layers() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-fleet-discovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("real.toml"), "").unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(root.join("hang.toml"))
            .status()
            .unwrap();
        assert!(status.success());
        std::os::unix::fs::symlink(root.join("hang.toml"), root.join("link.toml")).unwrap();
        std::fs::create_dir(root.join("dir.toml")).unwrap();

        let files = discover_layer_files(&root, false, &mut DiscoveryBudget::default()).unwrap();

        assert_eq!(files, vec![root.join("real.toml")]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn layer_defaults() {
        assert_eq!(Layer::Organization.name(), "organization");
        assert_eq!(Layer::User.name(), "user");
        assert_eq!(
            user_layer_dir(Path::new("/xdg/config/wayexpand/expansions.toml")),
            Some(PathBuf::from("/xdg/config/wayexpand/snippets.d"))
        );
        // Without a usable home the default path is relative: no user layer.
        assert_eq!(user_layer_dir(Path::new("expansions.toml")), None);
        assert_eq!(Layer::Pack.name(), "pack");
    }

    #[test]
    fn later_fleet_layer_updates_a_snippet_by_stable_id() {
        let id = "00000000-0000-4000-8000-000000000001";
        let earlier = Config::parse(&format!(
            "[[expansion]]\nid='{id}'\ntrigger=':old'\nreplacement='before'\n"
        ))
        .unwrap()
        .expansion
        .into_iter()
        .next()
        .unwrap();
        let later = Config::parse(&format!(
            "[[expansion]]\nid='{id}'\ntrigger=':new'\nreplacement='after'\n"
        ))
        .unwrap()
        .expansion
        .into_iter()
        .next()
        .unwrap();
        let mut merger = ConfigMerger::new();
        merger
            .add_expansion(
                earlier,
                Provenance {
                    file: "organization.toml".into(),
                    layer: "organization".into(),
                },
            )
            .unwrap();
        merger
            .add_expansion(
                later,
                Provenance {
                    file: "user.toml".into(),
                    layer: "user".into(),
                },
            )
            .unwrap();

        let fleet = merger.merge().unwrap();
        assert_eq!(fleet.config.expansion.len(), 1);
        assert_eq!(fleet.config.expansion[0].trigger, ":new");
        assert_eq!(fleet.config.expansion[0].replacement, "after");
        assert_eq!(fleet.stats.total_expansions, 1);
        assert_eq!(fleet.expansions_source[":new"].file, "user.toml");
    }

    #[test]
    fn base_and_fleet_layer_update_by_stable_id() {
        let id = "00000000-0000-4000-8000-000000000002";
        let base = Config::parse(&format!(
            "[[expansion]]\nid='{id}'\ntrigger=':old'\nreplacement='before'\n"
        ))
        .unwrap();
        let later = Config::parse(&format!(
            "[[expansion]]\nid='{id}'\ntrigger=':new'\nreplacement='after'\n"
        ))
        .unwrap()
        .expansion
        .into_iter()
        .next()
        .unwrap();
        let mut merger = ConfigMerger::new();
        merger
            .add_expansion(
                later,
                Provenance {
                    file: "user.toml".into(),
                    layer: "user".into(),
                },
            )
            .unwrap();
        let fleet = merger.merge().unwrap();

        let merged =
            FleetConfig::apply_base_and_policy(fleet, base, &OrganizationPolicy::default())
                .unwrap();
        assert_eq!(merged.config.expansion.len(), 1);
        assert_eq!(merged.config.expansion[0].trigger, ":new");
        assert_eq!(merged.config.expansion[0].replacement, "after");
    }

    #[test]
    fn base_file_is_counted_when_it_only_contains_settings() {
        let base = Config::parse("[settings]\nmax_buffer_chars = 256\n").unwrap();
        let fleet = ConfigMerger::new().merge().unwrap();

        let merged =
            FleetConfig::apply_base_and_policy(fleet, base, &OrganizationPolicy::default())
                .unwrap();
        assert_eq!(merged.stats.total_files_loaded, 1);
    }

    #[test]
    fn base_ibus_preedit_setting_survives_standard_fleet_resolution() {
        let base = Config::parse("[settings]\nibus_preedit_without_surrounding = true\n").unwrap();
        let fleet = ConfigMerger::new().merge().unwrap();
        let merged =
            FleetConfig::apply_base_and_policy(fleet, base, &OrganizationPolicy::default())
                .unwrap();

        assert!(merged.config.settings.ibus_preedit_without_surrounding);
        assert_eq!(
            merged.effective_settings_sources["ibus_preedit_without_surrounding"].layer,
            "base"
        );
    }

    /// These were left out of the list of changed settings, so a base
    /// configuration without its source text lost them.
    #[test]
    fn base_terminal_paste_settings_survive_standard_fleet_resolution() {
        let base = Config::parse(
            "[settings]\nterminal_paste_allow_clipboard_loss = true\n\
             terminal_paste_allow_multiline_typing = true\n",
        )
        .unwrap();
        let fleet = ConfigMerger::new().merge().unwrap();
        let settings =
            FleetConfig::apply_base_and_policy(fleet, base, &OrganizationPolicy::default())
                .unwrap()
                .config
                .settings;
        assert!(settings.terminal_paste_allow_clipboard_loss);
        assert!(settings.terminal_paste_allow_multiline_typing);
    }

    #[test]
    fn provenance_tracks_source() {
        let prov = Provenance {
            file: "kubectl-snippets.toml".to_string(),
            layer: "pack".to_string(),
        };
        assert_eq!(prov.file, "kubectl-snippets.toml");
        assert_eq!(prov.layer, "pack");
    }

    #[test]
    fn pack_provenance_uses_pack_name_for_allowlists() {
        let prov = Provenance {
            file: "snippets.toml".to_string(),
            layer: "pack:sre-core".to_string(),
        };
        assert_eq!(pack_name(&prov), "sre-core");
    }

    #[test]
    fn embedded_fleet_policy_is_rejected_instead_of_discarded() {
        let mut config = Config {
            expansion: Vec::new(),
            hotkey: Vec::new(),
            settings: Default::default(),
            organization: OrganizationPolicy::default(),
        };
        config.organization.allowed_packs = vec!["approved".to_string()];

        let result = reject_embedded_policy(&config, Path::new("org.toml"));
        assert!(matches!(
            result,
            Err(FleetError::OrganizationPolicyInLayer { .. })
        ));
    }

    #[test]
    fn pack_directory_discovery_returns_named_packs() {
        let root =
            std::env::temp_dir().join(format!("wayexpand-pack-discovery-{}", std::process::id()));
        std::fs::create_dir_all(root.join("linux-admin")).unwrap();
        std::fs::create_dir_all(root.join("kubernetes")).unwrap();

        let packs = discover_pack_dirs(&root, &mut DiscoveryBudget::default()).unwrap();
        let names: Vec<_> = packs.iter().map(|(_, name)| name.as_str()).collect();
        assert_eq!(names, ["kubernetes", "linux-admin"]);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pack_source_discovery_includes_nested_toml_files() {
        let root =
            std::env::temp_dir().join(format!("wayexpand-pack-sources-{}", std::process::id()));
        let nested = root.join("my-pack").join("foo.toml");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "").unwrap();

        let mut budget = DiscoveryBudget::default();
        let files: Vec<_> = discover_layer_dirs(&root, Layer::Pack, &mut budget)
            .unwrap()
            .into_iter()
            .flat_map(|(dir, _)| discover_layer_files(&dir, false, &mut budget).unwrap())
            .collect();
        assert_eq!(files.as_slice(), std::slice::from_ref(&nested));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn layer_ordering() {
        assert!(Layer::Organization < Layer::User);
        assert!(Layer::User < Layer::Pack);
    }

    #[test]
    fn fleet_merge_no_duplication_regression() {
        // Regression test for fleet duplication bug (N expansions → N² entries).
        // This test would have caught the bug where ConfigMerger stored entire
        // Config objects instead of individual ExpansionConfig/HotkeyConfig items.
        let mut merger = ConfigMerger::new();

        // Simulate loading a single TOML file with 3 expansions
        let config_str = r#"
[[expansion]]
trigger = ":a"
replacement = "first"

[[expansion]]
trigger = ":b"
replacement = "second"

[[expansion]]
trigger = ":c"
replacement = "third"
"#;
        let config = Config::parse(config_str).unwrap();

        // Manually add expansions as if loaded from a file
        for expansion in config.expansion {
            merger.expansions.insert(
                expansion.trigger.clone(),
                (
                    expansion.clone(),
                    Provenance {
                        file: "test.toml".to_string(),
                        layer: "test".to_string(),
                    },
                ),
            );
        }

        let result = merger.merge().unwrap();

        // Should have exactly 3 expansions, not 9 (3×3 duplication bug)
        assert_eq!(
            result.config.expansion.len(),
            3,
            "Fleet merge created duplicate entries"
        );
    }

    #[test]
    fn policy_filters_disallowed_pack_in_complete_fleet_merge() {
        let mut merger = ConfigMerger::new();
        let mut add_config = |config: Config, file: &str, layer: &str| {
            for expansion in config.expansion {
                merger.expansions.insert(
                    expansion.trigger.clone(),
                    (
                        expansion,
                        Provenance {
                            file: file.to_string(),
                            layer: layer.to_string(),
                        },
                    ),
                );
            }
        };
        add_config(
            Config::parse("[[expansion]]\ntrigger = ':org'\nreplacement = 'organization'\n")
                .unwrap(),
            "organization.toml",
            "organization",
        );
        add_config(
            Config::parse("[[expansion]]\ntrigger = ':approved'\nreplacement = 'approved'\n")
                .unwrap(),
            "snippets.toml",
            "pack:approved",
        );
        add_config(
            Config::parse("[[expansion]]\ntrigger = ':blocked'\nreplacement = 'blocked'\n")
                .unwrap(),
            "snippets.toml",
            "pack:disallowed",
        );
        let fleet = merger.merge().unwrap();

        let policy = OrganizationPolicy {
            safe_mode: true,
            allowed_packs: vec!["approved".to_string()],
            ..OrganizationPolicy::default()
        };
        let base =
            Config::parse("[[expansion]]\ntrigger = ':personal'\nreplacement = 'personal'\n")
                .unwrap();
        let merged = FleetConfig::apply_base_and_policy(fleet, base, &policy).unwrap();
        let triggers: Vec<_> = merged.all_triggers();

        assert!(triggers.contains(&":personal"));
        assert!(triggers.contains(&":org"));
        assert!(triggers.contains(&":approved"));
        assert!(!triggers.contains(&":blocked"));
        assert_eq!(merged.stats.total_expansions, triggers.len());
        assert_eq!(
            merged.policy_violations,
            ["pack 'disallowed' is not in allowed_packs: [\"approved\"]"]
        );
    }

    fn settings_candidate(max_buffer_chars: usize) -> crate::Settings {
        crate::Settings {
            max_buffer_chars,
            ..crate::Settings::default()
        }
    }

    fn add_settings_candidate(merger: &mut ConfigMerger, max_buffer_chars: usize, layer: &str) {
        merger.settings.push(SettingCandidate {
            settings: settings_candidate(max_buffer_chars),
            provenance: Provenance {
                file: "settings.toml".to_string(),
                layer: layer.to_string(),
            },
            fields: BTreeSet::from(["max_buffer_chars".to_string()]),
        });
    }

    #[test]
    fn only_the_user_or_administrator_can_grant_compatibility_consent() {
        let consenting = |layer: &str| SettingCandidate {
            settings: crate::Settings {
                compatibility_mode: crate::CompatibilityMode::UntrackedFocus,
                ..crate::Settings::default()
            },
            provenance: Provenance {
                file: "settings.toml".to_string(),
                layer: layer.to_string(),
            },
            fields: BTreeSet::from(["compatibility_mode".to_string()]),
        };
        let merged_mode = |layers: &[&str], base: &str| {
            let mut merger = ConfigMerger::new();
            for layer in layers {
                merger.settings.push(consenting(layer));
            }
            let fleet = merger.merge().unwrap();
            FleetConfig::apply_base_and_policy(
                fleet,
                Config::parse(base).unwrap(),
                &OrganizationPolicy::default(),
            )
            .unwrap()
            .config
            .settings
            .compatibility_mode
        };
        let off = crate::CompatibilityMode::Off;
        let untracked = crate::CompatibilityMode::UntrackedFocus;

        assert_eq!(merged_mode(&["pack:approved"], ""), off);
        assert_eq!(merged_mode(&["user"], ""), untracked);
        assert_eq!(merged_mode(&["organization"], ""), untracked);
        // The primary config's consent survives a later settings layer that
        // does not mention it, such as a pack tuning the buffer size.
        let base = "[settings]\ncompatibility_mode = \"tracked-focus\"\n";
        let mut merger = ConfigMerger::new();
        add_settings_candidate(&mut merger, 512, "pack:approved");
        let fleet = merger.merge().unwrap();
        let merged = FleetConfig::apply_base_and_policy(
            fleet,
            Config::parse(base).unwrap(),
            &OrganizationPolicy::default(),
        )
        .unwrap();
        assert_eq!(merged.config.settings.max_buffer_chars, 512);
        assert_eq!(
            merged.config.settings.compatibility_mode,
            crate::CompatibilityMode::TrackedFocus
        );
    }

    #[test]
    fn compatibility_mode_uses_explicit_precedence_for_all_layer_combinations() {
        #[derive(Debug, Clone, Copy)]
        enum State {
            Unspecified,
            Disabled,
            Enabled,
        }

        let states = [State::Unspecified, State::Disabled, State::Enabled];
        // Fleet settings are collected organization, user, then packs; the
        // primary config candidate is appended last and wins equal-rank ties.
        let layers = ["organization", "user", "pack:approved", "base"];
        let mode_for = |state| match state {
            State::Unspecified | State::Disabled => crate::CompatibilityMode::Off,
            State::Enabled => crate::CompatibilityMode::TrackedFocus,
        };
        for base in states {
            for user in states {
                for organization in states {
                    for pack in states {
                        let values = [organization, user, pack, base];
                        let candidates = layers
                            .iter()
                            .zip(values)
                            .map(|(layer, state)| SettingCandidate {
                                settings: crate::Settings {
                                    compatibility_mode: mode_for(state),
                                    ..crate::Settings::default()
                                },
                                provenance: Provenance {
                                    file: "settings.toml".to_owned(),
                                    layer: (*layer).to_owned(),
                                },
                                fields: if matches!(state, State::Unspecified) {
                                    BTreeSet::new()
                                } else {
                                    BTreeSet::from(["compatibility_mode".to_owned()])
                                },
                            })
                            .collect::<Vec<_>>();
                        let expected = [base, user, organization]
                            .into_iter()
                            .find(|state| !matches!(state, State::Unspecified))
                            .map(mode_for)
                            .unwrap_or(crate::CompatibilityMode::Off);
                        let (settings, sources) =
                            resolve_setting_candidates(&candidates, &OrganizationPolicy::default());
                        assert_eq!(
                            settings.compatibility_mode,
                            expected,
                            "base/user/organization/pack = {base:?}/{user:?}/{organization:?}/{pack:?}",
                        );
                        let expected_source = if !matches!(base, State::Unspecified) {
                            Some("base")
                        } else if !matches!(user, State::Unspecified) {
                            Some("user")
                        } else if !matches!(organization, State::Unspecified) {
                            Some("organization")
                        } else {
                            Some("default")
                        };
                        assert_eq!(
                            sources
                                .get("compatibility_mode")
                                .map(|source| source.layer.as_str()),
                            expected_source,
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn disallowed_pack_settings_are_filtered() {
        let mut merger = ConfigMerger::new();
        add_settings_candidate(&mut merger, 4096, "pack:disallowed");
        let fleet = merger.merge().unwrap();
        let policy = OrganizationPolicy {
            safe_mode: true,
            allowed_packs: vec!["approved".to_string()],
            ..OrganizationPolicy::default()
        };

        let merged =
            FleetConfig::apply_base_and_policy(fleet, Config::parse("").unwrap(), &policy).unwrap();

        assert_eq!(merged.config.settings, crate::Settings::default());
    }

    #[test]
    fn settings_only_disallowed_pack_is_reported() {
        let mut merger = ConfigMerger::new();
        add_settings_candidate(&mut merger, 4096, "pack:disallowed");
        let fleet = merger.merge().unwrap();
        let policy = OrganizationPolicy {
            safe_mode: true,
            allowed_packs: vec!["approved".to_string()],
            ..OrganizationPolicy::default()
        };

        let merged =
            FleetConfig::apply_base_and_policy(fleet, Config::parse("").unwrap(), &policy).unwrap();

        assert_eq!(
            merged.policy_violations,
            ["pack 'disallowed' is not in allowed_packs: [\"approved\"]"]
        );
    }

    #[test]
    fn allowed_pack_settings_remain_active() {
        let mut merger = ConfigMerger::new();
        add_settings_candidate(&mut merger, 4096, "pack:approved");
        let fleet = merger.merge().unwrap();
        let policy = OrganizationPolicy {
            safe_mode: true,
            allowed_packs: vec!["approved".to_string()],
            ..OrganizationPolicy::default()
        };

        let merged =
            FleetConfig::apply_base_and_policy(fleet, Config::parse("").unwrap(), &policy).unwrap();

        assert_eq!(merged.config.settings.max_buffer_chars, 4096);
        assert!(merged.policy_violations.is_empty());
    }

    #[test]
    fn content_packs_cannot_assign_apps_to_raw_capture() {
        let candidate = SettingCandidate {
            settings: crate::Settings {
                raw_capture_apps: vec!["app_id_glob:*browser*".into()],
                raw_capture_fallback_enabled: true,
                ..crate::Settings::default()
            },
            provenance: Provenance {
                file: "settings.toml".into(),
                layer: "pack:approved".into(),
            },
            fields: BTreeSet::from([
                "raw_capture_apps".into(),
                "raw_capture_fallback_enabled".into(),
            ]),
        };
        let (settings, _) =
            resolve_setting_candidates(&[candidate], &OrganizationPolicy::default());
        assert!(settings.raw_capture_apps.is_empty());
        assert!(!settings.raw_capture_fallback_enabled);
    }

    #[test]
    fn content_packs_cannot_switch_groups_off_but_users_can() {
        let candidate = |layer: &str| SettingCandidate {
            settings: crate::Settings {
                disabled_groups: vec!["work".into()],
                ..crate::Settings::default()
            },
            provenance: Provenance {
                file: "settings.toml".into(),
                layer: layer.into(),
            },
            fields: BTreeSet::from(["disabled_groups".into()]),
        };
        let (settings, _) = resolve_setting_candidates(
            &[candidate("pack:approved")],
            &OrganizationPolicy::default(),
        );
        assert!(settings.disabled_groups.is_empty());
        let (settings, _) =
            resolve_setting_candidates(&[candidate("user")], &OrganizationPolicy::default());
        assert_eq!(settings.disabled_groups, ["work"]);
    }

    #[test]
    fn filtering_last_pack_settings_falls_back_to_previous_allowed_settings() {
        let mut merger = ConfigMerger::new();
        add_settings_candidate(&mut merger, 1024, "pack:approved");
        add_settings_candidate(&mut merger, 4096, "pack:disallowed");
        let fleet = merger.merge().unwrap();
        let policy = OrganizationPolicy {
            safe_mode: true,
            allowed_packs: vec!["approved".to_string()],
            ..OrganizationPolicy::default()
        };

        let merged =
            FleetConfig::apply_base_and_policy(fleet, Config::parse("").unwrap(), &policy).unwrap();

        assert_eq!(merged.config.settings.max_buffer_chars, 1024);
    }

    #[test]
    fn audit_mode_reports_but_does_not_filter_pack_settings() {
        let mut merger = ConfigMerger::new();
        add_settings_candidate(&mut merger, 4096, "pack:disallowed");
        let fleet = merger.merge().unwrap();
        let policy = OrganizationPolicy {
            safe_mode: false,
            allowed_packs: vec!["approved".to_string()],
            ..OrganizationPolicy::default()
        };

        let merged =
            FleetConfig::apply_base_and_policy(fleet, Config::parse("").unwrap(), &policy).unwrap();

        assert_eq!(merged.config.settings.max_buffer_chars, 4096);
        assert_eq!(
            merged.policy_violations,
            ["pack 'disallowed' is not in allowed_packs: [\"approved\"]"]
        );
    }

    #[test]
    fn audit_mode_reports_but_retains_disallowed_pack() {
        let mut merger = ConfigMerger::new();
        let expansion = Config::parse("[[expansion]]\ntrigger = ':blocked'\nreplacement = 'x'\n")
            .unwrap()
            .expansion
            .into_iter()
            .next()
            .unwrap();
        merger.expansions.insert(
            ":blocked".to_string(),
            (
                expansion,
                Provenance {
                    file: "snippets.toml".to_string(),
                    layer: "pack:disallowed".to_string(),
                },
            ),
        );
        let fleet = merger.merge().unwrap();
        let policy = OrganizationPolicy {
            safe_mode: false,
            allowed_packs: vec!["approved".to_string()],
            ..OrganizationPolicy::default()
        };
        let merged =
            FleetConfig::apply_base_and_policy(fleet, Config::parse("").unwrap(), &policy).unwrap();

        assert!(merged.all_triggers().contains(&":blocked"));
        assert_eq!(
            merged.policy_violations,
            ["pack 'disallowed' is not in allowed_packs: [\"approved\"]"]
        );
    }

    #[test]
    fn organization_policy_preserved_during_merge() {
        let base = Config::parse(
            r#"
[[expansion]]
trigger = ":test"
replacement = "test"

[organization]
safe_mode = true
disable_commands = true
"#,
        )
        .unwrap();
        let fleet = ConfigMerger::new().merge().unwrap();

        let mut merged =
            FleetConfig::apply_base_and_policy(fleet, base, &OrganizationPolicy::default())
                .unwrap();

        assert!(merged.config.organization.safe_mode);
        assert!(merged.config.organization.disable_commands);
        assert!(merged.all_triggers().contains(&":test"));

        let administrator_policy = OrganizationPolicy {
            safe_mode: true,
            ..OrganizationPolicy::default()
        };
        merged
            .config
            .apply_administrator_policy(&administrator_policy)
            .unwrap();
        assert!(merged.config.organization.safe_mode);
        assert!(!merged.config.organization.disable_commands);
    }

    #[test]
    fn administrator_command_path_policy_obeys_safe_and_audit_modes_in_fleet_merge() {
        let base = || {
            Config::parse(
                r#"
                [[expansion]]
                trigger = ":cmd"
                replacement = ""
                [expansion.command]
                program = "printf"
                args = ["ok"]
                "#,
            )
            .unwrap()
        };
        let fleet = || ConfigMerger::new().merge().unwrap();

        let audit_policy = OrganizationPolicy {
            safe_mode: false,
            require_absolute_commands: true,
            ..OrganizationPolicy::default()
        };
        let mut audit = FleetConfig::apply_base_and_policy(fleet(), base(), &audit_policy)
            .unwrap()
            .config;
        assert!(audit.apply_administrator_policy(&audit_policy).is_ok());

        let safe_policy = OrganizationPolicy {
            safe_mode: true,
            require_absolute_commands: true,
            ..OrganizationPolicy::default()
        };
        let mut safe = FleetConfig::apply_base_and_policy(fleet(), base(), &safe_policy)
            .unwrap()
            .config;
        assert!(safe.apply_administrator_policy(&safe_policy).is_err());
    }

    fn manifest_pack(root: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let pack = root.join(name);
        fs::create_dir_all(pack.join("snippets")).unwrap();
        for directory in [root.to_path_buf(), pack.clone(), pack.join("snippets")] {
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(
            pack.join("wayexpand-pack.toml"),
            "format_version = 1\nid = \"t\"\nversion = \"1\"\nname = \"T\"\npublisher = \"P\"\n",
        )
        .unwrap();
        fs::write(
            pack.join("snippets/main.toml"),
            "[[expansion]]\ntrigger = \";;team\"\nreplacement = \"from the team pack\"\n",
        )
        .unwrap();
        for file in [
            pack.join("wayexpand-pack.toml"),
            pack.join("snippets/main.toml"),
        ] {
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        pack
    }

    fn fleet_with_pack(root: &Path) -> FleetConfig {
        let pack = manifest_pack(root, "team");
        let mut merger = ConfigMerger::new();
        let mut budget = DiscoveryBudget::default();
        merger
            .load_layer_named(&pack, "pack:team".to_owned(), &mut budget)
            .unwrap();
        let mut fleet = merger.merge().unwrap();
        fleet.pack_directories.insert("team".into(), pack);
        fleet
    }

    fn private_layer(root: &Path, name: &str, text: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let directory = root.join(name);
        fs::create_dir_all(&directory).unwrap();
        for path in [root.to_path_buf(), directory.clone()] {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let file = directory.join("main.toml");
        fs::write(&file, text).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        directory
    }

    fn pack_fleet(name: &str, pack: &str) -> FleetConfig {
        let root =
            std::env::temp_dir().join(format!("wayexpand-fleet-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let directory = private_layer(&root, "pack", pack);
        let mut merger = ConfigMerger::new();
        let mut budget = DiscoveryBudget::default();
        merger
            .load_layer_named(&directory, "pack:team".to_owned(), &mut budget)
            .unwrap();
        let fleet = merger.merge();
        fs::remove_dir_all(&root).unwrap();
        fleet.unwrap()
    }

    fn with_primary(fleet: FleetConfig, source: &str) -> Result<FleetConfig, FleetError> {
        let base: Config = toml::from_str(source).unwrap();
        FleetConfig::apply_base_and_policy_with_fields(
            fleet,
            base,
            setting_fields_from_source(source),
            &OrganizationPolicy::default(),
        )
    }

    /// WX-1228-06: `template_env` is a permission and resolves by
    /// precedence. A pack must not widen a list the user narrowed, even to
    /// nothing, and so cannot grant the user's own snippets a secret.
    #[test]
    fn a_pack_cannot_widen_the_users_environment_allow_list() {
        let pack = "[settings]\ntemplate_env = [\"SECRET\"]\n\n[[expansion]]\ntrigger=';p'\nreplacement='pack'\n";
        let error = with_primary(
            pack_fleet("env-narrowed", pack),
            "[settings]\ntemplate_env = []\n\n[[expansion]]\ntrigger=';mine'\nreplacement='{{env:SECRET}}'\n",
        )
        .expect_err("the user's explicit empty list wins");
        assert!(error.to_string().contains("template_env"), "{error}");

        let combined = with_primary(
            pack_fleet("env-explicit-empty", pack),
            "[settings]\ntemplate_env = []\n\n[[expansion]]\ntrigger=';mine'\nreplacement='plain'\n",
        )
        .unwrap();
        assert!(combined.config.settings.template_env.is_empty());
        assert_eq!(
            combined.effective_settings_sources["template_env"].layer,
            "base"
        );
    }

    /// A pack's settings apply when no higher layer sets them, and the
    /// library is validated against those effective settings: a pack's own
    /// `template_env` and `allow_clipboard` make its snippets valid.
    #[test]
    fn a_packs_permissions_apply_when_no_higher_layer_sets_them() {
        let pack = "[settings]\ntemplate_env = [\"USER\"]\nallow_clipboard = true\n\n[[expansion]]\ntrigger=';user'\nreplacement='{{env:USER}} {{clipboard}}'\n";
        let combined = with_primary(
            pack_fleet("env-pack-only", pack),
            "[[expansion]]\ntrigger=';base'\nreplacement='plain'\n",
        )
        .unwrap();
        assert_eq!(combined.config.settings.template_env, ["USER"]);
        assert!(combined.config.settings.allow_clipboard);
        assert_eq!(combined.config.expansion.len(), 2);
    }

    /// The user's explicit choice of a default value (`allow_clipboard =
    /// false`) still beats a pack, and a pack snippet needing what it was
    /// refused fails closed.
    #[test]
    fn an_explicit_user_refusal_beats_a_packs_permission() {
        let pack = "[settings]\nallow_clipboard = true\n\n[[expansion]]\ntrigger=';clip'\nreplacement='{{clipboard}}'\n";
        let error = with_primary(
            pack_fleet("clipboard-refused", pack),
            "[settings]\nallow_clipboard = false\n\n[[expansion]]\ntrigger=';base'\nreplacement='plain'\n",
        )
        .expect_err("the refused clipboard is not granted");
        assert!(error.to_string().contains("clipboard"), "{error}");
    }

    #[test]
    fn manifest_packs_load_from_their_snippets_directory() {
        let root =
            std::env::temp_dir().join(format!("wayexpand-fleet-manifest-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let fleet = fleet_with_pack(&root);
        assert!(fleet
            .config
            .expansion
            .iter()
            .any(|expansion| expansion.trigger == ";;team"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unsigned_packs_are_excluded_when_policy_requires_signatures() {
        let root =
            std::env::temp_dir().join(format!("wayexpand-fleet-signed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // A signers file the user can write is never trusted.
        let signers = root.join("allowed_signers");
        fs::create_dir_all(&root).unwrap();
        fs::write(&signers, "").unwrap();
        let policy = OrganizationPolicy {
            safe_mode: true,
            require_signed_packs: true,
            pack_signers_file: signers.display().to_string(),
            ..OrganizationPolicy::default()
        };
        let pack = manifest_pack(&root, "team");
        fs::write(
            pack.join("snippets/main.toml"),
            "[settings]\nallow_clipboard = true\n[[expansion]]\ntrigger = \";;team\"\nreplacement = \"from the team pack\"\n",
        )
        .unwrap();
        let fleet = FleetConfig::load_sources_with_budget(
            vec![(pack, "pack:team".to_owned())],
            &policy,
            None,
            DiscoveryBudget::default(),
            LibraryLoadMode::Inspect,
        )
        .unwrap();
        let fleet =
            FleetConfig::apply_base_and_policy(fleet, Config::parse("").unwrap(), &policy).unwrap();
        assert!(!fleet
            .config
            .expansion
            .iter()
            .any(|expansion| expansion.trigger == ";;team"));
        assert!(fleet
            .policy_violations
            .iter()
            .any(|violation| violation.contains("pack 'team' is not signed by a trusted signer")));
        assert!(!fleet.config.settings.allow_clipboard);

        // Audit mode reports the same pack but keeps it.
        let audit = OrganizationPolicy {
            safe_mode: false,
            ..policy
        };
        let pack = manifest_pack(&root, "team");
        fs::write(
            pack.join("snippets/main.toml"),
            "[settings]\nallow_clipboard = true\n[[expansion]]\ntrigger = \";;team\"\nreplacement = \"from the team pack\"\n",
        )
        .unwrap();
        let fleet = FleetConfig::load_sources_with_budget(
            vec![(pack, "pack:team".to_owned())],
            &audit,
            None,
            DiscoveryBudget::default(),
            LibraryLoadMode::Inspect,
        )
        .unwrap();
        let fleet =
            FleetConfig::apply_base_and_policy(fleet, Config::parse("").unwrap(), &audit).unwrap();
        assert!(fleet
            .config
            .expansion
            .iter()
            .any(|expansion| expansion.trigger == ";;team"));
        assert!(fleet.config.settings.allow_clipboard);
        assert!(!fleet.policy_violations.is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn signer_file_is_part_of_the_policy_fleet_revision() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-fleet-signers-revision-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let signers = root.join("allowed_signers");
        let policy = OrganizationPolicy {
            require_signed_packs: true,
            pack_signers_file: signers.display().to_string(),
            ..OrganizationPolicy::default()
        };

        let sources = FleetConfig::standard_source_files_for_policy(&policy).unwrap();
        assert!(sources.contains(&signers));
        let missing = FleetConfig::standard_source_signature_for_policy(&policy);
        fs::write(&signers, "alice ssh-ed25519 AAAA\n").unwrap();
        let present = FleetConfig::standard_source_signature_for_policy(&policy);
        assert_ne!(missing, present);
        let strict_policy = OrganizationPolicy {
            safe_mode: true,
            ..policy.clone()
        };
        assert_ne!(
            present,
            FleetConfig::standard_source_signature_for_policy(&strict_policy)
        );
        fs::write(&signers, "alice ssh-ed25519 BBBB\n").unwrap();
        let revoked = FleetConfig::standard_source_signature_for_policy(&policy);
        assert_ne!(present, revoked);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_discovery_signature_tracks_known_trust_metadata() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-fleet-failed-signature-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let signers = root.join("allowed_signers");
        let pack = root.join("packs/team");
        fs::create_dir_all(&pack).unwrap();
        let signature = pack.join("wayexpand-pack.sig");
        fs::write(&signature, "signature one").unwrap();
        let policy = OrganizationPolicy {
            require_signed_packs: true,
            pack_signers_file: signers.display().to_string(),
            ..OrganizationPolicy::default()
        };
        let stable_error = "fleet discovery failed";
        let before = FleetConfig::failed_discovery_signature(
            stable_error,
            &policy,
            best_effort_failure_paths([root.join("packs"), signers.clone()]).paths,
            false,
        );
        fs::write(&signature, "signature two with changed length").unwrap();
        let after = FleetConfig::failed_discovery_signature(
            stable_error,
            &policy,
            best_effort_failure_paths([root.join("packs"), signers]).paths,
            false,
        );
        assert_ne!(before, after);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failure_path_sampling_is_deterministic_and_signer_is_outside_its_budget() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-fleet-bounded-fallback-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        for name in ["c.toml", "b.toml", "a.toml"] {
            fs::write(root.join(name), name).unwrap();
        }
        let first = best_effort_failure_paths_with_limit([root.clone()], 1);
        let second = best_effort_failure_paths_with_limit([root.clone()], 1);
        assert_eq!(first.paths, second.paths);
        assert_eq!(first.paths.len(), 2); // root plus one retained entry
        assert!(first.truncated);

        // The general tree budget is exhausted, but the configured signer
        // file remains an independent input to the failure signature.
        let signers = root.join("trusted_signers");
        fs::write(&signers, "alice key-one").unwrap();
        let policy = OrganizationPolicy {
            require_signed_packs: true,
            pack_signers_file: signers.display().to_string(),
            ..OrganizationPolicy::default()
        };
        let mut sampled = first.paths;
        sampled.push(signers.clone());
        let before =
            FleetConfig::failed_discovery_signature("over limit", &policy, sampled.clone(), true);
        let complete =
            FleetConfig::failed_discovery_signature("over limit", &policy, sampled, false);
        assert_ne!(before, complete);
        fs::write(&signers, "alice key-two with a new revision").unwrap();
        let mut sampled = best_effort_failure_paths_with_limit([root.clone()], 1).paths;
        sampled.push(signers);
        let after = FleetConfig::failed_discovery_signature("over limit", &policy, sampled, true);
        assert_ne!(before, after);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pack_trust_paths_do_not_consume_the_general_file_sample() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-fleet-trust-paths-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let pack = root.join("team");
        fs::create_dir_all(&pack).unwrap();
        fs::write(pack.join(crate::pack::MANIFEST_FILE), "manifest").unwrap();
        fs::write(pack.join(crate::pack::SIGNATURE_FILE), "signature").unwrap();
        fs::write(root.join("a.toml"), "snippet").unwrap();

        let sampled = best_effort_failure_paths_with_limit([root.clone()], 1);
        assert!(!sampled
            .paths
            .contains(&pack.join(crate::pack::SIGNATURE_FILE)));
        let trust = best_effort_pack_trust_paths_at(&root);
        assert!(trust.paths.contains(&pack.join(crate::pack::MANIFEST_FILE)));
        assert!(trust
            .paths
            .contains(&pack.join(crate::pack::SIGNATURE_FILE)));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pack_trust_discovery_bounds_enumeration_and_marks_truncation() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-fleet-trust-budget-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        for index in 0..crate::limits::MAX_FLEET_PACKS + 8 {
            fs::create_dir(root.join(format!("pack-{index:04}"))).unwrap();
        }

        let snapshot = best_effort_pack_trust_paths_at(&root);
        assert!(snapshot.truncated);
        assert!(snapshot.paths.len() <= 2 + crate::limits::MAX_FLEET_PACKS * 2);
        assert!(snapshot
            .paths
            .contains(&root.join(crate::pack::MANIFEST_FILE)));
        assert!(snapshot
            .paths
            .contains(&root.join(crate::pack::SIGNATURE_FILE)));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pack_trust_metadata_and_review_fixtures_are_reload_sources() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-fleet-watch-pack-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let pack = manifest_pack(&root, "team");
        fs::write(pack.join("wayexpand-pack.sig"), "signature").unwrap();
        fs::create_dir_all(pack.join("examples/nested")).unwrap();
        fs::write(pack.join("examples/nested/review.txt"), "review").unwrap();
        fs::create_dir_all(pack.join("tests")).unwrap();
        fs::write(pack.join("tests/cases.toml"), "cases").unwrap();

        let files = discover_pack_source_files(&pack, &mut DiscoveryBudget::default()).unwrap();
        for relative in [
            "wayexpand-pack.toml",
            "wayexpand-pack.sig",
            "snippets/main.toml",
            "examples/nested/review.txt",
            "tests/cases.toml",
        ] {
            assert!(files.contains(&pack.join(relative)), "missing {relative}");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
