//! Application-profile libraries for IBus input contexts (WX-1229-02).
//!
//! The daemon serves `profiles/<name>.toml` while an application assigned
//! to that profile has focus. The IBus engine serves many input contexts at
//! once, so each context chooses its library from the authenticated
//! application its matcher sees, using the same decision as the daemon
//! ([`wayexpand_core::ProfileAssignments::select`]). Assigned profiles are
//! loaded, merged with the same snippet layers as the primary library, and
//! validated against administrator policy off the key path; a context only
//! swaps an already validated library. An unknown application (while
//! assignments exist) or an assigned profile that cannot be loaded pauses
//! matching in that context instead of serving another library.

use super::{
    telemetry::{IbusProfileStatus, IbusTelemetry},
    ProfileChoice, ProfilePause,
};
use std::{
    collections::HashMap,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tracing::warn;
use wayexpand_core::{
    profile_assignments_path, profile_library_path, ConfigStore, FleetConfig, OrganizationPolicy,
    ProfileAssignments, ProfileSelection, ValidatedConfig,
};

/// How often the loader compares the assignment file, the assigned profile
/// files and the snippet layers with what it last built.
const PROFILE_POLL: Duration = Duration::from_secs(1);

/// Builds attempted before serving a library whose sources kept changing.
const BUILD_ATTEMPTS: usize = 3;

/// The validated libraries of every assigned profile, replaced as a whole.
#[derive(Default)]
pub(crate) struct ProfileLibraries {
    assignments: ProfileAssignments,
    /// The assignment file was rejected before any valid version was read:
    /// no context may guess which library an application should get.
    assignments_unavailable: bool,
    /// `None`: the profile's library could not be loaded or validated.
    libraries: HashMap<String, Option<Arc<ValidatedConfig>>>,
}

impl ProfileLibraries {
    /// The library a context focused on `app_id` must serve.
    pub(crate) fn choose(
        &self,
        app_id: Option<&str>,
        primary: &Arc<ValidatedConfig>,
    ) -> ProfileChoice {
        if self.assignments_unavailable {
            return ProfileChoice::Pause(ProfilePause::ProfileUnavailable);
        }
        match self.assignments.select(app_id) {
            ProfileSelection::Base => ProfileChoice::Library {
                profile: None,
                validated: Arc::clone(primary),
            },
            ProfileSelection::Assigned(name) => match self.libraries.get(name) {
                Some(Some(validated)) => ProfileChoice::Library {
                    profile: Some(name.to_owned()),
                    validated: Arc::clone(validated),
                },
                _ => ProfileChoice::Pause(ProfilePause::ProfileUnavailable),
            },
            ProfileSelection::UnknownApplication => {
                ProfileChoice::Pause(ProfilePause::UnknownApplication)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tests(
        assignments: &[(&str, &str)],
        libraries: &[(&str, Option<Arc<ValidatedConfig>>)],
    ) -> Self {
        Self {
            assignments: ProfileAssignments {
                applications: assignments
                    .iter()
                    .map(|(app, profile)| ((*app).to_owned(), (*profile).to_owned()))
                    .collect(),
            },
            assignments_unavailable: false,
            libraries: libraries
                .iter()
                .map(|(name, library)| ((*name).to_owned(), library.clone()))
                .collect(),
        }
    }

    fn status(&self, assignments_error: Option<String>) -> IbusProfileStatus {
        IbusProfileStatus {
            assigned_applications: self.assignments.applications.len(),
            profiles_loaded: self.libraries.values().filter(|l| l.is_some()).count(),
            profiles_failed: self.libraries.values().filter(|l| l.is_none()).count(),
            assignments_error,
            assignments_unavailable: self.assignments_unavailable,
        }
    }
}

/// What every input context needs to choose its library. `primary` is the
/// factory's own primary-library slot; `None` disables profile routing
/// (contexts then serve whatever the factory publishes, as before).
#[derive(Clone, Default)]
pub(crate) struct ProfileRouting {
    pub(crate) libraries: Arc<Mutex<Arc<ProfileLibraries>>>,
    pub(crate) primary: Option<Arc<Mutex<Arc<ValidatedConfig>>>>,
}

impl ProfileRouting {
    pub(crate) fn new(primary: Arc<Mutex<Arc<ValidatedConfig>>>) -> Self {
        Self {
            libraries: Arc::default(),
            primary: Some(primary),
        }
    }

    /// Choose and apply the library for `adapter`'s focused application.
    /// Lock order is the primary-library slot, then the libraries, then the
    /// adapter, matching the factory's reload order (config first).
    pub(crate) fn apply(
        &self,
        adapter: &Mutex<super::IbusEngineAdapter>,
        prepare: impl FnOnce(&mut super::IbusEngineAdapter),
    ) -> bool {
        let Some(primary_slot) = &self.primary else {
            return match adapter.lock() {
                Ok(mut adapter) => {
                    prepare(&mut adapter);
                    true
                }
                Err(_) => false,
            };
        };
        let Ok(primary) = primary_slot.lock() else {
            return false;
        };
        let libraries = match self.libraries.lock() {
            Ok(libraries) => Arc::clone(&libraries),
            Err(_) => return false,
        };
        let Ok(mut adapter) = adapter.lock() else {
            return false;
        };
        prepare(&mut adapter);
        let choice = libraries.choose(adapter.focused_app_id(), &primary);
        drop(primary);
        adapter.apply_profile_choice(choice);
        true
    }
}

/// Identity of one source file: device, inode, size and modification time.
type FileStamp = Option<(u64, u64, u64, i64, i64)>;

fn stamp(path: &Path) -> FileStamp {
    std::fs::symlink_metadata(path).ok().map(|metadata| {
        (
            metadata.dev(),
            metadata.ino(),
            metadata.size(),
            metadata.mtime(),
            metadata.mtime_nsec(),
        )
    })
}

/// Load the libraries for `assignments`, each built like the primary
/// library: the profile file, the same snippet layers when `fleet` is set,
/// then administrator policy.
fn build_libraries(
    primary_path: &Path,
    assignments: &ProfileAssignments,
    fleet: bool,
    policy: &OrganizationPolicy,
) -> HashMap<String, Option<Arc<ValidatedConfig>>> {
    let mut libraries = HashMap::new();
    for profile in assignments.applications.values() {
        if libraries.contains_key(profile) {
            continue;
        }
        let path = profile_library_path(primary_path, Some(profile));
        let built = ConfigStore::load(&path)
            .map_err(|error| error.safe_summary())
            .and_then(|store| {
                super::service::build_effective_config(&store.snapshot(), fleet, policy)
                    .map(|(validated, _)| validated)
            });
        let library = match built {
            Ok(validated) => Some(validated),
            Err(error) => {
                warn!(
                    profile = %profile,
                    error = %error,
                    "application profile could not be served; its applications pause matching"
                );
                None
            }
        };
        libraries.insert(profile.clone(), library);
    }
    libraries
}

/// Everything a rebuild depends on.
#[derive(PartialEq, Eq)]
struct SourceSignature {
    assignments: FileStamp,
    profiles: Vec<(String, FileStamp)>,
    layers: u64,
}

fn signature(
    primary_path: &Path,
    assignments: Option<&ProfileAssignments>,
    fleet: bool,
    policy: &OrganizationPolicy,
) -> SourceSignature {
    let mut profiles: Vec<(String, FileStamp)> = assignments
        .into_iter()
        .flat_map(|assignments| assignments.applications.values())
        .map(|profile| {
            (
                profile.clone(),
                stamp(&profile_library_path(primary_path, Some(profile))),
            )
        })
        .collect();
    profiles.sort();
    profiles.dedup();
    SourceSignature {
        assignments: stamp(&profile_assignments_path(primary_path)),
        profiles,
        layers: if fleet {
            FleetConfig::standard_source_signature_for_policy(policy)
        } else {
            0
        },
    }
}

/// Load the profile libraries once, synchronously, so the first contexts
/// already route correctly; then keep them current on a background thread.
pub(crate) fn start_profile_loader(
    routing: &ProfileRouting,
    primary_path: PathBuf,
    fleet: bool,
    policy: Arc<OrganizationPolicy>,
    telemetry: Arc<IbusTelemetry>,
) -> std::io::Result<()> {
    let libraries = Arc::clone(&routing.libraries);
    let mut last: Option<ProfileAssignments> = None;
    let mut built: Option<SourceSignature> = None;
    refresh(
        &libraries,
        &primary_path,
        fleet,
        &policy,
        &telemetry,
        &mut last,
        &mut built,
    );
    std::thread::Builder::new()
        .name("wayexpand-ibus-profiles".into())
        .spawn(move || loop {
            std::thread::sleep(PROFILE_POLL);
            refresh(
                &libraries,
                &primary_path,
                fleet,
                &policy,
                &telemetry,
                &mut last,
                &mut built,
            );
        })
        .map(|_| ())
}

fn refresh(
    libraries: &Mutex<Arc<ProfileLibraries>>,
    primary_path: &Path,
    fleet: bool,
    policy: &OrganizationPolicy,
    telemetry: &IbusTelemetry,
    last_valid: &mut Option<ProfileAssignments>,
    built: &mut Option<SourceSignature>,
) {
    // Like the daemon, a rejected assignment file keeps the last valid
    // assignments; with none, every context pauses rather than guessing.
    let (assignments, assignments_error) =
        match ProfileAssignments::load(&profile_assignments_path(primary_path)) {
            Ok(assignments) => {
                *last_valid = Some(assignments.clone());
                (Some(assignments), None)
            }
            Err(error) => (last_valid.clone(), Some(error.to_string())),
        };
    let mut current = signature(primary_path, assignments.as_ref(), fleet, policy);
    if built.as_ref() == Some(&current) {
        return;
    }
    let next = match assignments {
        Some(assignments) => {
            // Loading a library can rewrite its file (snippet ID migration),
            // and a user can save during the build: rebuild until the
            // sources are the same before and after, as the daemon does.
            let mut profile_libraries = HashMap::new();
            for _ in 0..BUILD_ATTEMPTS {
                profile_libraries = build_libraries(primary_path, &assignments, fleet, policy);
                let after = signature(primary_path, Some(&assignments), fleet, policy);
                let stable = after == current;
                current = after;
                if stable {
                    break;
                }
            }
            ProfileLibraries {
                assignments,
                assignments_unavailable: false,
                libraries: profile_libraries,
            }
        }
        None => ProfileLibraries {
            assignments_unavailable: true,
            ..ProfileLibraries::default()
        },
    };
    telemetry.set_application_profiles(next.status(assignments_error));
    if let Ok(mut slot) = libraries.lock() {
        *slot = Arc::new(next);
    }
    *built = Some(current);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use wayexpand_core::Config;

    fn validated(source: &str) -> Arc<ValidatedConfig> {
        Arc::new(Config::parse(source).unwrap().validate_snapshot().unwrap())
    }

    fn libraries() -> (ProfileLibraries, Arc<ValidatedConfig>) {
        let work = validated("[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Work\"\n");
        let primary = validated("[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Home\"\n");
        let libraries = ProfileLibraries {
            assignments: ProfileAssignments {
                applications: BTreeMap::from([
                    ("org.example.work".into(), "work".into()),
                    ("org.example.broken".into(), "broken".into()),
                ]),
            },
            assignments_unavailable: false,
            libraries: HashMap::from([("work".into(), Some(work)), ("broken".into(), None)]),
        };
        (libraries, primary)
    }

    fn private_dir(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn private_file(path: &Path, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn replacement(choice: ProfileChoice) -> Option<String> {
        match choice {
            ProfileChoice::Library { validated, .. } => {
                let mut engine = wayexpand_core::ExpansionEngine::from_validated(validated);
                let mut out = None;
                for event in [
                    wayexpand_core::InputEvent::TextChar(';'),
                    wayexpand_core::InputEvent::TextChar('s'),
                    wayexpand_core::InputEvent::TextChar('i'),
                    wayexpand_core::InputEvent::TextChar('g'),
                    wayexpand_core::InputEvent::Delimiter(' '),
                ] {
                    if let Some(result) = engine.process(event).into_iter().next() {
                        out = Some(result.insert.to_string());
                    }
                }
                out
            }
            ProfileChoice::Pause(_) => None,
        }
    }

    /// The loader builds assigned profiles from their files, rebuilds one
    /// when it changes, pauses an application whose profile cannot load,
    /// and keeps the last valid assignments when the file is rejected.
    #[test]
    fn the_loader_follows_profile_files_and_fails_closed() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-ibus-profiles-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        private_dir(&root);
        let primary_path = root.join("expansions.toml");
        private_file(&primary_path, "");
        let profiles = root.join("profiles");
        private_dir(&profiles);
        private_file(
            &profiles.join("applications.toml"),
            "[applications]\n\"org.example.work\" = \"work\"\n\"org.example.bad\" = \"bad\"\n",
        );
        private_file(
            &profiles.join("work.toml"),
            "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Work v1\"\n",
        );
        private_file(&profiles.join("bad.toml"), "[[expansion]]\ntrigger = \n");
        let primary = validated("[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Home\"\n");
        let slot = Mutex::new(Arc::new(ProfileLibraries::default()));
        let telemetry = IbusTelemetry::new();
        let policy = OrganizationPolicy::default();
        let (mut last, mut built) = (None, None);
        let mut refresh_now = || {
            refresh(
                &slot,
                &primary_path,
                false,
                &policy,
                &telemetry,
                &mut last,
                &mut built,
            );
            Arc::clone(&slot.lock().unwrap())
        };

        let libraries = refresh_now();
        assert_eq!(
            replacement(libraries.choose(Some("org.example.work"), &primary)).as_deref(),
            Some("Work v1")
        );
        assert!(matches!(
            libraries.choose(Some("org.example.bad"), &primary),
            ProfileChoice::Pause(ProfilePause::ProfileUnavailable)
        ));
        let status = telemetry.snapshot().application_profiles.unwrap();
        assert_eq!(
            (
                status.assigned_applications,
                status.profiles_loaded,
                status.profiles_failed
            ),
            (2, 1, 1)
        );

        // An unchanged source is not rebuilt.
        assert!(Arc::ptr_eq(&libraries, &refresh_now()));

        // Editing the profile file serves the new library.
        std::thread::sleep(Duration::from_millis(20));
        private_file(
            &profiles.join("work.toml"),
            "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Work v2 longer\"\n",
        );
        let libraries = refresh_now();
        assert_eq!(
            replacement(libraries.choose(Some("org.example.work"), &primary)).as_deref(),
            Some("Work v2 longer")
        );

        // A rejected assignment file keeps the last valid assignments and
        // reports why.
        private_file(
            &profiles.join("applications.toml"),
            "[applications]\n\"org.example.work\" = \"Not Valid\"\n",
        );
        let libraries = refresh_now();
        assert!(matches!(
            libraries.choose(Some("org.example.work"), &primary),
            ProfileChoice::Library {
                profile: Some(_),
                ..
            }
        ));
        assert!(telemetry
            .snapshot()
            .application_profiles
            .unwrap()
            .assignments_error
            .is_some());

        // With no valid assignments ever read, every context pauses.
        let fresh = Mutex::new(Arc::new(ProfileLibraries::default()));
        let (mut last, mut built) = (None, None);
        refresh(
            &fresh,
            &primary_path,
            false,
            &policy,
            &telemetry,
            &mut last,
            &mut built,
        );
        assert!(matches!(
            fresh
                .lock()
                .unwrap()
                .choose(Some("org.example.mail"), &primary),
            ProfileChoice::Pause(ProfilePause::ProfileUnavailable)
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn contexts_get_their_application_profile_or_pause() {
        let (libraries, primary) = libraries();
        match libraries.choose(Some("org.example.work"), &primary) {
            ProfileChoice::Library { profile, validated } => {
                assert_eq!(profile.as_deref(), Some("work"));
                assert!(!Arc::ptr_eq(&validated, &primary));
            }
            ProfileChoice::Pause(reason) => panic!("paused: {reason:?}"),
        }
        match libraries.choose(Some("org.example.mail"), &primary) {
            ProfileChoice::Library { profile, validated } => {
                assert_eq!(profile, None);
                assert!(Arc::ptr_eq(&validated, &primary));
            }
            ProfileChoice::Pause(reason) => panic!("paused: {reason:?}"),
        }
        assert!(matches!(
            libraries.choose(None, &primary),
            ProfileChoice::Pause(ProfilePause::UnknownApplication)
        ));
        assert!(matches!(
            libraries.choose(Some("org.example.broken"), &primary),
            ProfileChoice::Pause(ProfilePause::ProfileUnavailable)
        ));
        let unavailable = ProfileLibraries {
            assignments_unavailable: true,
            ..ProfileLibraries::default()
        };
        assert!(matches!(
            unavailable.choose(Some("org.example.mail"), &primary),
            ProfileChoice::Pause(ProfilePause::ProfileUnavailable)
        ));
        // No assignments: every context serves the primary library, even
        // with unknown focus, exactly as before profiles existed.
        assert!(matches!(
            ProfileLibraries::default().choose(None, &primary),
            ProfileChoice::Library { profile: None, .. }
        ));
    }
}
