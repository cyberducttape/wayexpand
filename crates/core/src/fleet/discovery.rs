//! Fleet layer and pack discovery.

use super::{require_root_owned, ConfigError, FleetError, Layer, OrganizationPolicy, Provenance};
use crate::limits::{MAX_FLEET_DIRECTORY_DEPTH, MAX_FLEET_FILES, MAX_FLEET_PACKS};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub(super) fn standard_layer_dirs_with_budget(
    budget: &mut DiscoveryBudget,
) -> Result<Vec<(PathBuf, String)>, FleetError> {
    let mut sources = Vec::new();
    for layer in [Layer::Organization, Layer::User, Layer::Pack] {
        let Some(dir) = layer.default_dir() else {
            continue;
        };
        if !dir.exists() {
            continue;
        }
        sources.extend(discover_layer_dirs(&dir, layer, budget)?);
    }
    Ok(sources)
}

pub(super) fn discover_layer_dirs(
    dir: &Path,
    layer: Layer,
    budget: &mut DiscoveryBudget,
) -> Result<Vec<(PathBuf, String)>, FleetError> {
    if layer != Layer::Pack {
        return Ok(vec![(dir.to_path_buf(), layer.name().to_string())]);
    }
    budget.record_pack()?; // The legacy root pack also consumes one slot.
    let mut dirs = vec![(dir.to_path_buf(), "pack:root".to_string())];
    dirs.extend(
        discover_pack_dirs(dir, budget)?
            .into_iter()
            .map(|(pack_dir, name)| (pack_dir, format!("pack:{name}"))),
    );
    Ok(dirs)
}

pub(super) fn discover_layer_files(
    dir: &Path,
    is_organization: bool,
    budget: &mut DiscoveryBudget,
) -> Result<Vec<PathBuf>, FleetError> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    // A manifest pack (`wayexpand pack` format) keeps its snippets in
    // `snippets/`; its manifest and signature are not snippet files.
    if !is_organization && dir.join("wayexpand-pack.toml").is_file() {
        return discover_layer_files(&dir.join("snippets"), false, budget);
    }
    if is_organization {
        let metadata = fs::symlink_metadata(dir).map_err(|source| {
            FleetError::Config(ConfigError::Read {
                path: dir.display().to_string(),
                source,
            })
        })?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() || metadata.mode() & 0o022 != 0 {
            return Err(FleetError::InvalidOrganizationDirectory {
                path: dir.display().to_string(),
            });
        }
        require_root_owned(dir, &metadata)?;
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|source| {
        FleetError::Config(ConfigError::Read {
            path: dir.display().to_string(),
            source,
        })
    })? {
        let entry = entry.map_err(|source| {
            FleetError::Config(ConfigError::Read {
                path: dir.display().to_string(),
                source,
            })
        })?;
        budget.record_entry(&entry.file_name())?;
        // Only regular files (directly or through a symlink, as the loader
        // follows them) are snippet layers; a FIFO or device named `*.toml`
        // must never reach a reader.
        if entry.file_name().to_string_lossy().ends_with(".toml")
            && fs::metadata(entry.path()).is_ok_and(|metadata| metadata.file_type().is_file())
        {
            budget.record_file()?;
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}

/// Files whose contents or metadata can affect pack admission. These must be
/// watched together with snippet TOML so signer or manifest changes reload
/// the authenticated snapshot.
pub(super) fn discover_pack_source_files(
    dir: &Path,
    budget: &mut DiscoveryBudget,
) -> Result<Vec<PathBuf>, FleetError> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = discover_layer_files(dir, false, budget)?;
    for name in ["wayexpand-pack.toml", "wayexpand-pack.sig"] {
        let path = dir.join(name);
        if fs::metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            budget.record_file()?;
            files.push(path);
        }
    }
    for directory in ["examples", "tests"] {
        let path = dir.join(directory);
        if path.is_dir() {
            collect_regular_files(&path, &mut files, 0, budget)?;
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn collect_regular_files(
    dir: &Path,
    files: &mut Vec<PathBuf>,
    depth: usize,
    budget: &mut DiscoveryBudget,
) -> Result<(), FleetError> {
    if depth > MAX_FLEET_DIRECTORY_DEPTH {
        return Err(FleetError::LimitExceeded {
            resource: "directory traversal depth",
            maximum: MAX_FLEET_DIRECTORY_DEPTH,
        });
    }
    for entry in fs::read_dir(dir).map_err(|source| {
        FleetError::Config(ConfigError::Read {
            path: dir.display().to_string(),
            source,
        })
    })? {
        let entry = entry.map_err(|source| {
            FleetError::Config(ConfigError::Read {
                path: dir.display().to_string(),
                source,
            })
        })?;
        budget.record_entry(&entry.file_name())?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|source| {
            FleetError::Config(ConfigError::Read {
                path: path.display().to_string(),
                source,
            })
        })?;
        if metadata.file_type().is_dir() {
            collect_regular_files(&path, files, depth.saturating_add(1), budget)?;
        } else if metadata.file_type().is_file() {
            budget.record_file()?;
            files.push(path);
        }
    }
    Ok(())
}

pub(super) fn discover_pack_dirs(
    dir: &Path,
    budget: &mut DiscoveryBudget,
) -> Result<Vec<(PathBuf, String)>, FleetError> {
    let mut pack_dirs = Vec::new();
    for entry in fs::read_dir(dir).map_err(|source| {
        FleetError::Config(ConfigError::Read {
            path: dir.display().to_string(),
            source,
        })
    })? {
        let entry = entry.map_err(|source| {
            FleetError::Config(ConfigError::Read {
                path: dir.display().to_string(),
                source,
            })
        })?;
        budget.record_entry(&entry.file_name())?;
        if entry
            .file_type()
            .map_err(|source| {
                FleetError::Config(ConfigError::Read {
                    path: entry.path().display().to_string(),
                    source,
                })
            })?
            .is_dir()
        {
            budget.record_pack()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            pack_dirs.push((entry.path(), name));
        }
    }
    pack_dirs.sort_by(|left, right| left.1.cmp(&right.1));
    Ok(pack_dirs)
}

#[derive(Default)]
pub(super) struct DiscoveryBudget {
    files: usize,
    entries: usize,
    /// Loading a file creates `.<name>.wayexpand.lock` beside it, so these
    /// would otherwise halve the entry budget after the first load. They have
    /// their own budget of the same size, which still bounds the walk.
    lock_entries: usize,
    packs: usize,
}

/// The lock file `ConfigWriteLock` creates beside a loaded file.
fn is_config_lock_name(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        name.len() > ".wayexpand.lock".len() + 1
            && name.starts_with('.')
            && name.ends_with(".wayexpand.lock")
    })
}

impl DiscoveryBudget {
    pub(super) fn with_base_file() -> Self {
        Self {
            files: 1,
            ..Self::default()
        }
    }

    fn record_entry(&mut self, name: &std::ffi::OsStr) -> Result<(), FleetError> {
        if is_config_lock_name(name) {
            self.lock_entries = self.lock_entries.saturating_add(1);
            if self.lock_entries > MAX_FLEET_FILES {
                return Err(FleetError::LimitExceeded {
                    resource: "aggregate fleet lock file count",
                    maximum: MAX_FLEET_FILES,
                });
            }
            return Ok(());
        }
        self.entries = self.entries.saturating_add(1);
        if self.entries > MAX_FLEET_FILES {
            return Err(FleetError::LimitExceeded {
                resource: "aggregate fleet directory entry count",
                maximum: MAX_FLEET_FILES,
            });
        }
        Ok(())
    }

    pub(super) fn record_file(&mut self) -> Result<(), FleetError> {
        self.files = self.files.saturating_add(1);
        if self.files > MAX_FLEET_FILES {
            return Err(FleetError::LimitExceeded {
                resource: "source file count",
                maximum: MAX_FLEET_FILES,
            });
        }
        Ok(())
    }

    fn record_pack(&mut self) -> Result<(), FleetError> {
        self.packs = self.packs.saturating_add(1);
        if self.packs > MAX_FLEET_PACKS {
            return Err(FleetError::LimitExceeded {
                resource: "pack count",
                maximum: MAX_FLEET_PACKS,
            });
        }
        Ok(())
    }
}

pub(super) fn pack_name(provenance: &Provenance) -> &str {
    provenance
        .layer
        .strip_prefix("pack:")
        .or_else(|| provenance.file.split('/').next())
        .unwrap_or(provenance.file.as_str())
        .trim_end_matches(".toml")
}

pub(super) fn settings_source_allowed(
    provenance: &Provenance,
    policy: &OrganizationPolicy,
) -> bool {
    if !policy.safe_mode || policy.allowed_packs.is_empty() {
        return true;
    }
    provenance.layer == "organization"
        || provenance.layer == "user"
        || !provenance.layer.starts_with("pack:")
        || policy.pack_allowed(pack_name(provenance))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::MAX_FLEET_FILES;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-fleet-discovery-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn config_lock_files_do_not_use_up_the_entry_budget() {
        let root = temp_root();
        // More snippet files than half the limit: with a lock file beside
        // each (as after the first load), the entries exceed the limit.
        let count = MAX_FLEET_FILES / 2 + 8;
        for index in 0..count {
            fs::write(root.join(format!("f{index:05}.toml")), "").unwrap();
            fs::write(root.join(format!(".f{index:05}.toml.wayexpand.lock")), "").unwrap();
        }
        let files = discover_layer_files(&root, false, &mut DiscoveryBudget::default()).unwrap();
        assert_eq!(files.len(), count);

        // Lock-like names still have a bound of their own.
        let mut budget = DiscoveryBudget {
            lock_entries: MAX_FLEET_FILES,
            ..DiscoveryBudget::default()
        };
        assert!(matches!(
            discover_layer_files(&root, false, &mut budget),
            Err(FleetError::LimitExceeded {
                resource: "aggregate fleet lock file count",
                ..
            })
        ));
        assert!(!is_config_lock_name(std::ffi::OsStr::new(
            ".wayexpand.lock"
        )));
        assert!(!is_config_lock_name(std::ffi::OsStr::new("a.toml")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn pack_source_file_budget_is_shared_across_directories() {
        let root = temp_root();
        let packs = [root.join("first"), root.join("second")];
        for pack in &packs {
            fs::create_dir_all(pack.join("snippets")).unwrap();
            fs::write(pack.join("wayexpand-pack.toml"), "format_version = 1\n").unwrap();
            fs::write(pack.join("snippets/main.toml"), "[[expansion]]\n").unwrap();
        }
        let mut budget = DiscoveryBudget {
            files: MAX_FLEET_FILES - 2,
            ..DiscoveryBudget::default()
        };

        discover_pack_source_files(&packs[0], &mut budget).unwrap();
        assert!(matches!(
            discover_pack_source_files(&packs[1], &mut budget),
            Err(FleetError::LimitExceeded {
                resource: "source file count",
                maximum: MAX_FLEET_FILES
            })
        ));

        fs::remove_dir_all(root).unwrap();
    }
}
