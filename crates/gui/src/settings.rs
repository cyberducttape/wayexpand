use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use serde::{Deserialize, Serialize};

use crate::{colorpack::ColorPack, lang::Language};
use wayexpand_core::FontScale;

/// GUI-only display preferences. This file is deliberately separate from the
/// expansion configuration so a preferences parse failure never blocks editing.
pub(crate) struct GuiPrefs {
    pub(crate) language: Language,
    pub(crate) colorpack: ColorPack,
    pub(crate) font_scale: FontScale,
    /// `None` means no preference has been saved; the caller should use the
    /// desktop theme on first launch.
    pub(crate) dark_mode: Option<bool>,
    /// Whether the user verified automatic expansion, chose copy-only use,
    /// or skipped the guide for the default configuration (legacy field).
    pub(crate) onboarding_completed: bool,
    /// Legacy marker for the config where an older build created its sample.
    pub(crate) onboarding_test_snippet_created_for: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct OnboardingState {
    pub(crate) completed_for: Vec<String>,
    pub(crate) tutorial_created_for: Vec<String>,
    pub(crate) test_required_for: Vec<String>,
    pub(crate) has_persisted_state: bool,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredOnboardingState {
    #[serde(default)]
    completed_for: Vec<String>,
    #[serde(default)]
    tutorial_created_for: Vec<String>,
    #[serde(default)]
    test_required_for: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredGuiPrefs {
    language: String,
    colorpack: String,
    #[serde(default)]
    font_scale: FontScale,
    #[serde(default)]
    dark_mode: Option<bool>,
    #[serde(default)]
    onboarding_completed: bool,
    #[serde(default)]
    onboarding_test_snippet_created_for: Option<String>,
}

fn gui_prefs_path() -> PathBuf {
    gui_state_dir().join("gui-prefs.toml")
}

fn onboarding_state_path() -> PathBuf {
    gui_state_dir().join("gui-onboarding.toml")
}

/// Where the GUI keeps its own state files: beside the configuration.
#[cfg(not(test))]
pub(crate) fn gui_state_dir() -> PathBuf {
    let config = wayexpand_core::default_config_path();
    config
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default()
}

/// Tests never touch the user's real preferences: every GUI test process
/// keeps its state in a private temporary directory.
#[cfg(test)]
pub(crate) fn gui_state_dir() -> PathBuf {
    std::env::temp_dir().join(format!("wayexpand-gui-test-state-{}", std::process::id()))
}

pub(crate) fn load_gui_prefs() -> GuiPrefs {
    let defaults = GuiPrefs {
        language: Language::from_env(),
        colorpack: ColorPack::Default,
        font_scale: FontScale::Normal,
        dark_mode: None,
        onboarding_completed: false,
        onboarding_test_snippet_created_for: None,
    };
    let Ok(contents) = fs::read_to_string(gui_prefs_path()) else {
        return defaults;
    };
    let Ok(stored) = toml_edit::de::from_str::<StoredGuiPrefs>(&contents) else {
        return defaults;
    };
    let (Some(language), Some(colorpack)) = (
        Language::from_code(&stored.language),
        ColorPack::from_code(&stored.colorpack),
    ) else {
        return defaults;
    };
    GuiPrefs {
        language,
        colorpack,
        font_scale: stored.font_scale,
        dark_mode: stored.dark_mode,
        onboarding_completed: stored.onboarding_completed,
        onboarding_test_snippet_created_for: stored.onboarding_test_snippet_created_for,
    }
}

pub(crate) fn load_onboarding_state() -> OnboardingState {
    load_onboarding_state_from(&onboarding_state_path())
}

fn load_onboarding_state_from(path: &std::path::Path) -> OnboardingState {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return OnboardingState::default();
        }
        // We cannot safely migrate the old global completion bit when the
        // sidecar may exist but cannot be read. Treat this as persisted state
        // with no confirmed completion, so setup remains visible.
        Err(_) => {
            return OnboardingState {
                has_persisted_state: true,
                ..OnboardingState::default()
            };
        }
    };
    let Ok(stored) = toml_edit::de::from_str::<StoredOnboardingState>(&contents) else {
        return OnboardingState {
            has_persisted_state: true,
            ..OnboardingState::default()
        };
    };
    OnboardingState {
        completed_for: stored.completed_for,
        tutorial_created_for: stored.tutorial_created_for,
        test_required_for: stored.test_required_for,
        has_persisted_state: true,
    }
}

pub(crate) fn save_onboarding_state(state: &OnboardingState) -> Result<(), String> {
    save_onboarding_state_at(&onboarding_state_path(), state)
}

fn save_onboarding_state_at(path: &std::path::Path, state: &OnboardingState) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "onboarding state path has no parent directory".to_owned())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("could not create onboarding state directory: {error}"))?;
    let stored = StoredOnboardingState {
        completed_for: state.completed_for.clone(),
        tutorial_created_for: state.tutorial_created_for.clone(),
        test_required_for: state.test_required_for.clone(),
    };
    let contents = toml_edit::ser::to_string_pretty(&stored)
        .map_err(|error| format!("could not serialize onboarding state: {error}"))?;
    write_gui_state_atomic(path, &contents, |parent| fs::File::open(parent)?.sync_all())
}

pub(crate) fn config_identity(path: &std::path::Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    canonical.to_string_lossy().into_owned()
}

pub(crate) fn matches_config_identity(identity: &str, path: &std::path::Path) -> bool {
    let canonical = config_identity(path);
    identity == canonical
        || identity == path.to_string_lossy()
        || config_identity(std::path::Path::new(identity)) == canonical
}

/// Resolve the legacy global completion bit to the default configuration,
/// then check completion for the config currently being opened.
pub(crate) fn migrate_onboarding_completion(
    config_path: &std::path::Path,
    legacy_default_completed: bool,
    completed_for: &mut Vec<String>,
) -> bool {
    if legacy_default_completed {
        let default_identity = config_identity(&wayexpand_core::default_config_path());
        if !completed_for.contains(&default_identity) {
            completed_for.push(default_identity);
        }
    }
    let config_identity = config_identity(config_path);
    completed_for
        .iter()
        .any(|identity| identity == &config_identity)
}

pub(crate) fn onboarding_completion_for_config(
    config_path: &std::path::Path,
    prefs: &GuiPrefs,
    state: &mut OnboardingState,
) -> bool {
    if !state.has_persisted_state {
        // Older builds stored one global completion bit and one tutorial
        // marker in gui-prefs.toml. Import them once; a valid sidecar is the
        // source of truth even when its completion list is empty.
        migrate_onboarding_completion(
            config_path,
            prefs.onboarding_completed,
            &mut state.completed_for,
        );
        if let Some(marker) = prefs.onboarding_test_snippet_created_for.as_ref() {
            if !state.tutorial_created_for.contains(marker) {
                state.tutorial_created_for.push(marker.clone());
            }
        }
    }
    migrate_onboarding_completion(config_path, false, &mut state.completed_for)
}

pub(crate) fn onboarding_test_required_for_config(
    config_path: &std::path::Path,
    state: &OnboardingState,
) -> bool {
    state
        .test_required_for
        .iter()
        .any(|identity| matches_config_identity(identity, config_path))
}

/// Saves display preferences atomically. A failure is returned to the caller
/// so the GUI can keep the new appearance while explaining that it will not
/// survive the next launch.
pub(crate) fn save_gui_prefs(
    language: Language,
    colorpack: ColorPack,
    font_scale: FontScale,
    dark_mode: bool,
    onboarding_completed: bool,
    onboarding_test_snippet_created_for: Option<String>,
) -> Result<(), String> {
    let path = gui_prefs_path();
    let parent = path
        .parent()
        .ok_or_else(|| "preferences path has no parent directory".to_owned())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("could not create preferences directory: {error}"))?;
    let stored = StoredGuiPrefs {
        language: language.code().to_owned(),
        colorpack: colorpack.code().to_owned(),
        font_scale,
        dark_mode: Some(dark_mode),
        onboarding_completed,
        onboarding_test_snippet_created_for,
    };
    let contents = toml_edit::ser::to_string_pretty(&stored)
        .map_err(|error| format!("could not serialize preferences: {error}"))?;
    write_gui_state_atomic(&path, &contents, |parent| {
        fs::File::open(parent)?.sync_all()
    })
}

pub(crate) fn write_gui_state_atomic(
    path: &std::path::Path,
    contents: &str,
    sync_directory: impl FnOnce(&std::path::Path) -> io::Result<()>,
) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "preferences path has no parent directory".to_owned())?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("gui-prefs.toml");
    let mut temporary = None;
    let mut file = None;
    let mut last_error = None;
    for attempt in 0..16 {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let candidate = parent.join(format!(
            ".{file_name}.tmp.{}.{}.{}",
            std::process::id(),
            nonce,
            attempt
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(opened) => {
                temporary = Some(candidate);
                file = Some(opened);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                last_error = Some(error);
            }
            Err(error) => {
                return Err(format!("could not create temporary state file: {error}"));
            }
        }
    }
    let temporary = temporary.ok_or_else(|| {
        format!(
            "could not allocate a unique temporary state file: {}",
            last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "temporary path collision".into())
        )
    })?;
    let mut file = file.expect("temporary state path and file are allocated together");
    let prepared = file
        .write_all(contents.as_bytes())
        .and_then(|()| file.sync_all());
    if let Err(error) = prepared {
        drop(file);
        let _ = fs::remove_file(&temporary);
        return Err(format!("could not write state file: {error}"));
    }
    drop(file);
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("could not replace state file: {error}"));
    }
    sync_directory(parent).map_err(|error| {
        format!(
            "state file was replaced, but syncing its parent directory failed; durability is uncertain: {error}"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_directory() -> PathBuf {
        static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        for _ in 0..100 {
            let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "wayexpand-gui-prefs-{}-{suffix}-{sequence}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("could not create test directory: {error}"),
            }
        }
        panic!("could not allocate a unique GUI preferences test directory")
    }

    #[test]
    fn malformed_boolean_is_rejected_instead_of_coerced() {
        let parsed = toml_edit::de::from_str::<StoredGuiPrefs>(
            "language = \"en\"\ncolorpack = \"default\"\ndark_mode = \"maybe\"\n",
        );
        assert!(parsed.is_err());
    }

    #[test]
    fn onboarding_completion_is_backward_compatible_and_persistable() {
        let legacy = toml_edit::de::from_str::<StoredGuiPrefs>(
            "language = \"en\"\ncolorpack = \"default\"\n",
        )
        .unwrap();
        assert!(!legacy.onboarding_completed);
        let completed = toml_edit::de::from_str::<StoredGuiPrefs>(
            "language = \"en\"\ncolorpack = \"default\"\nonboarding_completed = true\n",
        )
        .unwrap();
        assert!(completed.onboarding_completed);
    }

    #[test]
    fn onboarding_state_persists_and_reloads_completed_config_paths() {
        let directory = test_directory();
        let path = directory.join("gui-onboarding.toml");
        let state = OnboardingState {
            completed_for: vec!["/profiles/infra.toml".into()],
            tutorial_created_for: vec!["/profiles/infra.toml".into()],
            test_required_for: vec!["/profiles/infra.toml".into()],
            has_persisted_state: true,
        };
        save_onboarding_state_at(&path, &state).unwrap();

        let loaded = load_onboarding_state_from(&path);
        assert!(loaded.has_persisted_state);
        assert_eq!(loaded.completed_for, state.completed_for);
        assert_eq!(loaded.tutorial_created_for, state.tutorial_created_for);
        assert_eq!(loaded.test_required_for, state.test_required_for);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn config_identity_matches_equivalent_path_spellings() {
        let directory = test_directory();
        let path = directory.join("config.toml");
        fs::write(&path, "").unwrap();
        let alias = directory.join(".").join("config.toml");
        let alias_identity = alias.to_string_lossy();

        assert_ne!(alias_identity, config_identity(&path));
        assert!(matches_config_identity(&alias_identity, &path));
        assert!(matches_config_identity(&config_identity(&path), &alias));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn gui_preferences_keep_the_legacy_strict_schema() {
        let stored = StoredGuiPrefs {
            language: "en".into(),
            colorpack: "default".into(),
            font_scale: FontScale::Normal,
            dark_mode: Some(true),
            onboarding_completed: true,
            onboarding_test_snippet_created_for: Some("/profiles/infra.toml".into()),
        };
        let encoded = toml_edit::ser::to_string_pretty(&stored).unwrap();
        assert!(!encoded.contains("onboarding_completed_for ="));
        assert!(!encoded.contains("tutorial_created_for ="));
        assert!(toml_edit::de::from_str::<StoredGuiPrefs>(&encoded).is_ok());
    }

    #[test]
    fn onboarding_completion_is_per_config_and_migrates_the_legacy_default() {
        let default_path = wayexpand_core::default_config_path();
        let other_path = std::env::temp_dir().join("wayexpand-other-config.toml");
        let mut completed_for = Vec::new();

        assert!(!migrate_onboarding_completion(
            &other_path,
            true,
            &mut completed_for
        ));
        assert!(migrate_onboarding_completion(
            &default_path,
            true,
            &mut completed_for
        ));

        let other_identity = other_path.to_string_lossy().into_owned();
        completed_for.push(other_identity);
        assert!(migrate_onboarding_completion(
            &other_path,
            false,
            &mut completed_for
        ));
    }

    #[test]
    fn persisted_onboarding_state_overrides_legacy_completion() {
        let prefs = GuiPrefs {
            language: Language::English,
            colorpack: ColorPack::Default,
            font_scale: FontScale::Normal,
            dark_mode: Some(true),
            onboarding_completed: true,
            onboarding_test_snippet_created_for: None,
        };
        let mut state = OnboardingState {
            has_persisted_state: true,
            ..OnboardingState::default()
        };

        assert!(!onboarding_completion_for_config(
            &wayexpand_core::default_config_path(),
            &prefs,
            &mut state
        ));
        assert!(state.completed_for.is_empty());
    }

    #[test]
    fn malformed_onboarding_sidecar_does_not_migrate_legacy_completion() {
        let directory = test_directory();
        let path = directory.join("gui-onboarding.toml");
        fs::write(&path, "completed_for = [\"unfinished\"").unwrap();

        let prefs = GuiPrefs {
            language: Language::English,
            colorpack: ColorPack::Default,
            font_scale: FontScale::Normal,
            dark_mode: Some(true),
            onboarding_completed: true,
            onboarding_test_snippet_created_for: None,
        };
        let mut state = load_onboarding_state_from(&path);

        assert!(state.has_persisted_state);
        assert!(!onboarding_completion_for_config(
            &wayexpand_core::default_config_path(),
            &prefs,
            &mut state
        ));
        assert!(state.completed_for.is_empty());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_process_id_temp_file_does_not_block_preferences_save() {
        let directory = test_directory();
        let path = directory.join("gui-prefs.toml");
        let stale = directory.join(format!(".gui-prefs.toml.tmp-{}", std::process::id()));
        fs::write(&stale, "stale temp").unwrap();

        write_gui_state_atomic(&path, "language = \"en\"\n", |parent| {
            fs::File::open(parent)?.sync_all()
        })
        .unwrap();

        assert_eq!(fs::read_to_string(&stale).unwrap(), "stale temp");
        assert_eq!(fs::read_to_string(&path).unwrap(), "language = \"en\"\n");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn directory_sync_failure_reports_that_state_was_replaced() {
        let directory = test_directory();
        let path = directory.join("gui-prefs.toml");

        let error = write_gui_state_atomic(&path, "language = \"en\"\n", |_| {
            Err(io::Error::other("injected directory sync failure"))
        })
        .unwrap_err();

        assert!(error.contains("state file was replaced"));
        assert!(error.contains("durability is uncertain"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "language = \"en\"\n");
        fs::remove_dir_all(directory).unwrap();
    }
}
