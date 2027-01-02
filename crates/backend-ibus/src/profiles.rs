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
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tracing::warn;
use wayexpand_core::{
    profile_assignments_path, profile_library_path, ConfigStore, FleetConfig, InstallationSettings,
    OrganizationPolicy, ProfileAssignments, ProfileSelection, ValidatedConfig,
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
    /// The sources kept changing while being built: nothing coherent can
    /// be served yet, so every context pauses.
    sources_unsettled: bool,
    /// Increases with every publication; asynchronous output started under
    /// an older generation is discarded (WX-1229B-04).
    pub(crate) generation: u64,
    /// `None`: the profile's library could not be loaded or validated.
    libraries: HashMap<String, Option<Arc<ValidatedConfig>>>,
    /// The primary library's installation settings these profiles were
    /// built with. The factory publishes the primary separately, so a
    /// context can see a newer primary before the matching profiles; it
    /// then pauses instead of serving a profile with settings the user
    /// already changed (WX-1229D-04). `None`: no primary to compare with.
    installation: Option<InstallationSettings>,
}

impl ProfileLibraries {
    /// The library a context focused on `app_id` must serve.
    pub(crate) fn choose(
        &self,
        app_id: Option<&str>,
        primary: &Arc<ValidatedConfig>,
    ) -> ProfileChoice {
        if self.assignments_unavailable || self.sources_unsettled {
            return ProfileChoice::Pause(ProfilePause::ProfileUnavailable);
        }
        match self.assignments.select(app_id) {
            ProfileSelection::Base => ProfileChoice::Library {
                profile: None,
                validated: Arc::clone(primary),
            },
            ProfileSelection::Assigned(name) => match self.libraries.get(name) {
                Some(Some(_))
                    if self.installation.as_ref().is_some_and(|built_with| {
                        *built_with != InstallationSettings::of(&primary.config().settings)
                    }) =>
                {
                    ProfileChoice::Pause(ProfilePause::ProfileUnavailable)
                }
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
            sources_unsettled: false,
            installation: None,
            generation: 0,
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
            sources_unsettled: self.sources_unsettled,
            generation: self.generation,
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
    /// The user's expansion pause, shared by every context and kept current
    /// from the shared pause state (WX-1229D-01). Applied with every routing
    /// decision, so it covers keys and asynchronous completions alike, and
    /// independent of the profile pause, which a library choice clears.
    pub(crate) user_pause: Arc<UserPause>,
}

/// The user's pause and how many times it changed, in one atomic word, and
/// the outputs admitted under it (WX-1230-04).
///
/// A context applies the change count too: a pause followed by a resume
/// that both happened between two of its events must still retire the work
/// started before the pause, which the level alone would not show.
///
/// The linearization point of an automatic edit is its admission: with the
/// adapter locked, a key or completion is counted as in flight and only
/// then reads the pause (see [`ProfileRouting::admit_output`]). The pause
/// watcher changes the pause and then waits until no output is in flight
/// before it publishes the change. Both sides use sequentially consistent
/// operations, so either the admission sees the new pause, or the watcher
/// sees the admission and waits for its edit to finish: an acknowledged
/// pause is never followed by a newly authorized edit, and an edit already
/// authorized finishes whole instead of being cut off half way.
#[derive(Default)]
pub(crate) struct UserPause {
    word: AtomicU64,
    in_flight: AtomicU64,
}

/// One admitted output; it stops counting as in flight when dropped, also
/// across `.await` and on every error path.
pub(crate) struct OutputAdmission(Arc<UserPause>);

impl Drop for OutputAdmission {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl UserPause {
    /// Record `paused`; a repeated state is not a change.
    pub(crate) fn set(&self, paused: bool) {
        let _ = self
            .word
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                ((word & 1 == 1) != paused).then(|| (((word >> 1) + 1) << 1) | u64::from(paused))
            });
    }

    /// Record a new pause or resume operation: always a change, even when
    /// it repeats the level, so contexts retire work begun before it.
    pub(crate) fn change(&self, paused: bool) {
        let _ = self
            .word
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |word| {
                Some((((word >> 1) + 1) << 1) | u64::from(paused))
            });
    }

    /// The change count and the current level.
    pub(crate) fn get(&self) -> (u64, bool) {
        let word = self.word.load(Ordering::SeqCst);
        (word >> 1, word & 1 == 1)
    }

    /// Count one output as in flight until the returned admission drops.
    /// The caller reads the pause only after this.
    pub(crate) fn admit(self: &Arc<Self>) -> OutputAdmission {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        OutputAdmission(Arc::clone(self))
    }

    /// Wait up to `timeout` until no admitted output is in flight.
    pub(crate) fn drain(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self.in_flight.load(Ordering::SeqCst) == 0 {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> u64 {
        self.in_flight.load(Ordering::SeqCst)
    }
}

impl ProfileRouting {
    pub(crate) fn new(primary: Arc<Mutex<Arc<ValidatedConfig>>>) -> Self {
        Self {
            libraries: Arc::default(),
            primary: Some(primary),
            user_pause: Arc::default(),
        }
    }

    fn apply_user_pause(&self, adapter: &mut super::IbusEngineAdapter) {
        let (epoch, paused) = self.user_pause.get();
        adapter.set_user_pause(epoch, paused);
    }

    /// Admit one key or completion for output, with `adapter` locked: count
    /// it as in flight first, then apply the pause in effect now, which
    /// decides whether it may expand (WX-1230-04). Keep the admission until
    /// its output has been emitted or has failed.
    pub(crate) fn admit_output(&self, adapter: &mut super::IbusEngineAdapter) -> OutputAdmission {
        let admission = self.user_pause.admit();
        self.apply_user_pause(adapter);
        admission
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
                    self.apply_user_pause(&mut adapter);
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
        self.apply_user_pause(&mut adapter);
        let choice = libraries.choose(adapter.focused_app_id(), &primary);
        adapter.profile_primary = Some(Arc::clone(&primary));
        drop(primary);
        adapter.apply_profile_choice(choice);
        adapter.profile_generation = libraries.generation;
        true
    }

    /// Whether `adapter` serves the latest published profile generation and
    /// the primary library (with the installation's safety settings) now in
    /// effect. Called with the adapter locked, so both slots are only tried:
    /// a publication in progress counts as not current (the caller routes
    /// again). Together with the pause check of [`Self::admit_output`] this
    /// is the one authorization boundary for automatic output: profile
    /// generation, safety settings and the user's pause are all checked
    /// with the adapter locked, just before matching or emitting
    /// (WX-1230B-01).
    ///
    /// Linearization (WX-1229C-04): an output, and a key, is ordered at the
    /// moment it passes this check. A publication is ordered at its swap of
    /// the libraries or primary slot. So an output whose check saw
    /// generation N is ordered before generation N+1, even when N+1 is
    /// published while the output's signals are still being sent; that is
    /// indistinguishable from the publication landing a moment later. No
    /// output is ever emitted from a generation older than one that was
    /// published before its check. The slots are deliberately not held
    /// while signals are sent: a send under a lock that D-Bus handlers wait
    /// on (`apply`) is a deadlock risk, and holding it would add no ordering
    /// beyond the above.
    pub(crate) fn adapter_is_current(&self, adapter: &super::IbusEngineAdapter) -> bool {
        self.adapter_currency(adapter) == Currency::Current
    }

    /// [`Self::adapter_is_current`], telling a superseded routing from a
    /// slot that is merely held at the moment (by a publication, or by
    /// another context routing its own key): only the first means the
    /// routing is stale; the second is worth trying again at once.
    pub(crate) fn adapter_currency(&self, adapter: &super::IbusEngineAdapter) -> Currency {
        let Some(primary_slot) = &self.primary else {
            return Currency::Current;
        };
        let primary_current = match primary_slot.try_lock() {
            Ok(primary) => adapter
                .profile_primary
                .as_ref()
                .is_some_and(|applied| Arc::ptr_eq(applied, &primary)),
            Err(std::sync::TryLockError::WouldBlock) => return Currency::Busy,
            Err(std::sync::TryLockError::Poisoned(_)) => false,
        };
        if !primary_current {
            return Currency::Stale;
        }
        match self.libraries.try_lock() {
            Ok(libraries) if libraries.generation == adapter.profile_generation => {
                Currency::Current
            }
            Ok(_) | Err(std::sync::TryLockError::Poisoned(_)) => Currency::Stale,
            Err(std::sync::TryLockError::WouldBlock) => Currency::Busy,
        }
    }
}

/// Whether an adapter's routing is still the published one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Currency {
    Current,
    /// A newer profile generation or primary library was published.
    Stale,
    /// A slot was held at the moment of the check; try again.
    Busy,
}

/// Identity of one file's metadata: device, inode, size, modification time
/// and change time, then mode and owner. A permission repair (chmod 600),
/// which the loader requires, leaves the content alone and moves only the
/// change time, and two changes within one tick of a coarse filesystem
/// clock share that; so the permissions are compared themselves.
type MetadataStamp = (u64, u64, u64, i64, i64, i64, i64, u32, u32);

/// Identity of one source file: the path itself and, for a symlinked
/// library, the file it resolves to, so an edit to the target is seen.
type FileStamp = Option<(MetadataStamp, Option<MetadataStamp>)>;

#[cfg(test)]
thread_local! {
    /// Stands for a filesystem clock that does not advance during a test.
    static ONE_CLOCK_TICK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn metadata_stamp(metadata: &std::fs::Metadata) -> MetadataStamp {
    #[cfg(test)]
    if ONE_CLOCK_TICK.get() {
        let (device, inode, size, _, _, _, _, mode, owner) = stamp_fields(metadata);
        return (device, inode, size, 0, 0, 0, 0, mode, owner);
    }
    stamp_fields(metadata)
}

fn stamp_fields(metadata: &std::fs::Metadata) -> MetadataStamp {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.size(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
        metadata.mode(),
        metadata.uid(),
    )
}

fn stamp(path: &Path) -> FileStamp {
    let link = std::fs::symlink_metadata(path).ok()?;
    let target = link
        .file_type()
        .is_symlink()
        .then(|| {
            std::fs::metadata(path)
                .ok()
                .map(|metadata| metadata_stamp(&metadata))
        })
        .flatten();
    Some((metadata_stamp(&link), target))
}

/// Load the libraries for `assignments`, each built like the primary
/// library: the profile file, the same snippet layers when `fleet` is set,
/// then administrator policy.
fn build_libraries(
    primary_path: &Path,
    assignments: &ProfileAssignments,
    fleet: bool,
    policy: &OrganizationPolicy,
    installation: Option<&InstallationSettings>,
    reuse: &dyn Fn(&str) -> Option<Arc<ValidatedConfig>>,
) -> HashMap<String, Option<Arc<ValidatedConfig>>> {
    let mut libraries = HashMap::new();
    for profile in assignments.applications.values() {
        if libraries.contains_key(profile) {
            continue;
        }
        // WX-1229C-09: a profile whose sources did not change keeps its
        // validated library; only changed profiles are loaded again.
        if let Some(unchanged) = reuse(profile) {
            libraries.insert(profile.clone(), Some(unchanged));
            continue;
        }
        let path = profile_library_path(primary_path, Some(profile));
        // WX-1230F-07: a profile replaced by a link (or swapped for one
        // while it is read) is refused, never read through.
        let built = wayexpand_core::load_profile_member(&path, || ConfigStore::load(&path))
            .map_err(|error: wayexpand_core::ConfigError| error.safe_summary())
            .and_then(|store| {
                super::service::build_effective_config(
                    &store.snapshot(),
                    fleet,
                    policy,
                    installation,
                )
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

/// The library `previous` serves for `profile`, when it was built from
/// exactly the sources `current` records for it: the same profile file
/// stamp, snippet layers and inherited installation settings.
fn reusable_library(
    previous: Option<&ProfileLibraries>,
    previous_sources: Option<&SourceSignature>,
    current: &SourceSignature,
    profile: &str,
) -> Option<Arc<ValidatedConfig>> {
    let previous_sources = previous_sources?;
    if previous_sources.layers != current.layers
        || previous_sources.installation != current.installation
    {
        return None;
    }
    let stamp_of = |sources: &SourceSignature| {
        sources
            .profiles
            .iter()
            .find(|(name, _)| name == profile)
            .map(|(_, stamp)| *stamp)
    };
    let stamp = stamp_of(current)?;
    if stamp.is_none() || stamp_of(previous_sources) != Some(stamp) {
        return None;
    }
    previous?.libraries.get(profile).cloned().flatten()
}

/// Everything a rebuild depends on.
#[derive(Clone, PartialEq, Eq)]
struct SourceSignature {
    assignments: FileStamp,
    /// Why the assignments could not be read, if they could not. A repair
    /// that changes no file stamp (`chmod 700 profiles`, say) still changes
    /// this, so the cached failure is not kept.
    assignments_error: Option<String>,
    profiles: Vec<(String, FileStamp)>,
    layers: u64,
    /// The primary library's installation settings every profile inherits
    /// (WX-1229C-05): a primary reload that changes them rebuilds the
    /// profiles. `None` when profile routing has no primary slot (tests).
    installation: Option<InstallationSettings>,
}

/// `assignments_stamp` is the assignment file's stamp taken before
/// `assignments` was read from it, so an edit made after the read always
/// differs from the recorded signature and is picked up by the next poll.
fn signature(
    primary_path: &Path,
    assignments: Option<&ProfileAssignments>,
    assignments_stamp: FileStamp,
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
        assignments: assignments_stamp,
        assignments_error: None,
        profiles,
        layers: if fleet {
            FleetConfig::standard_source_signature_for_policy(policy)
        } else {
            0
        },
        installation: None,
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
    let primary = routing.primary.clone();
    let mut last: Option<ProfileAssignments> = None;
    let mut built: Option<SourceSignature> = None;
    refresh(
        &libraries,
        primary.as_deref(),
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
                primary.as_deref(),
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

#[allow(clippy::too_many_arguments)]
fn refresh(
    libraries: &Mutex<Arc<ProfileLibraries>>,
    primary: Option<&Mutex<Arc<ValidatedConfig>>>,
    primary_path: &Path,
    fleet: bool,
    policy: &OrganizationPolicy,
    telemetry: &IbusTelemetry,
    last_valid: &mut Option<ProfileAssignments>,
    built: &mut Option<SourceSignature>,
) {
    refresh_with(
        libraries,
        primary,
        primary_path,
        fleet,
        policy,
        telemetry,
        last_valid,
        built,
        &mut |_| {},
    );
}

/// Read the assignments and stamp every source a build depends on.
fn read_sources(
    primary: Option<&Mutex<Arc<ValidatedConfig>>>,
    primary_path: &Path,
    fleet: bool,
    policy: &OrganizationPolicy,
    last_valid: &mut Option<ProfileAssignments>,
) -> (Option<ProfileAssignments>, Option<String>, SourceSignature) {
    let assignments_path = profile_assignments_path(primary_path);
    let assignments_stamp = stamp(&assignments_path);
    // Like the daemon, a rejected assignment file keeps the last valid
    // assignments; with none, every context pauses rather than guessing.
    let loaded = match ProfileAssignments::load_for_primary(primary_path) {
        // Another library's profiles (WX-1231G-01): none for this one,
        // which is served alone.
        Err(wayexpand_core::ProfileAssignmentsError::ForeignOwner { .. }) => {
            Ok(ProfileAssignments::default())
        }
        other => other,
    };
    let (assignments, assignments_error) = match loaded {
        Ok(assignments) => {
            *last_valid = Some(assignments.clone());
            (Some(assignments), None)
        }
        // The status is shown by readiness checks: no application IDs.
        Err(error) => (last_valid.clone(), Some(error.safe_summary())),
    };
    let mut sources = signature(
        primary_path,
        assignments.as_ref(),
        assignments_stamp,
        fleet,
        policy,
    );
    sources.assignments_error = assignments_error.clone();
    sources.installation = primary.and_then(|primary| {
        primary
            .lock()
            .ok()
            .map(|primary| InstallationSettings::of(&primary.config().settings))
    });
    (assignments, assignments_error, sources)
}

/// WX-1229B-03: publish only a coherent generation. Each attempt reads the
/// assignments and stamps every source, builds, then stamps every source
/// again, the assignment file included: only a build whose sources did not
/// change meanwhile is published. When every attempt saw a change, nothing
/// built is served; every context pauses (rather than risk serving an
/// application the wrong profile) and the next poll tries again.
/// `after_build` runs between a build and its check (tests use it to change
/// sources at an exact point).
#[allow(clippy::too_many_arguments)]
fn refresh_with(
    libraries: &Mutex<Arc<ProfileLibraries>>,
    primary: Option<&Mutex<Arc<ValidatedConfig>>>,
    primary_path: &Path,
    fleet: bool,
    policy: &OrganizationPolicy,
    telemetry: &IbusTelemetry,
    last_valid: &mut Option<ProfileAssignments>,
    built: &mut Option<SourceSignature>,
    after_build: &mut dyn FnMut(usize),
) {
    let previous_generation = libraries
        .lock()
        .map(|slot| slot.generation)
        .unwrap_or_default();
    // The last coherent publication and the sources it was built from:
    // `built` is recorded only with a coherent publication.
    let previous_published = libraries.lock().ok().map(|slot| Arc::clone(&slot));
    let previous_sources = built.clone();
    let mut published = None;
    for attempt in 0..BUILD_ATTEMPTS {
        let (assignments, assignments_error, before) =
            read_sources(primary, primary_path, fleet, policy, last_valid);
        if attempt == 0 && built.as_ref() == Some(&before) {
            return;
        }
        let Some(assignments) = assignments else {
            // Nothing to build: the unavailable state is coherent as read.
            published = Some((
                ProfileLibraries {
                    assignments_unavailable: true,
                    ..ProfileLibraries::default()
                },
                assignments_error,
                before,
            ));
            break;
        };
        let reuse = |profile: &str| {
            reusable_library(
                previous_published.as_deref(),
                previous_sources.as_ref(),
                &before,
                profile,
            )
        };
        let profile_libraries = build_libraries(
            primary_path,
            &assignments,
            fleet,
            policy,
            before.installation.as_ref(),
            &reuse,
        );
        after_build(attempt);
        // Read with the same fallback, so a rejected file still being
        // rejected compares equal.
        let mut fallback = last_valid.clone();
        let (_, _, after) = read_sources(primary, primary_path, fleet, policy, &mut fallback);
        if after == before {
            published = Some((
                ProfileLibraries {
                    assignments,
                    libraries: profile_libraries,
                    installation: before.installation.clone(),
                    ..ProfileLibraries::default()
                },
                assignments_error,
                before,
            ));
            break;
        }
    }
    let (mut next, assignments_error, current) = match published {
        Some((next, error, current)) => (next, error, Some(current)),
        None => {
            warn!("application profile sources kept changing while being loaded; matching pauses until they settle");
            (
                ProfileLibraries {
                    sources_unsettled: true,
                    ..ProfileLibraries::default()
                },
                None,
                None,
            )
        }
    };
    next.generation = previous_generation.wrapping_add(1).max(1);
    telemetry.set_application_profiles(next.status(assignments_error));
    if let Ok(mut slot) = libraries.lock() {
        *slot = Arc::new(next);
    }
    // An unsettled state is not recorded as built: the next poll tries again.
    *built = current;
}

#[cfg(test)]
mod tests {
    /// WX-1230-04: an output admitted before a pause change holds back
    /// the change's acknowledgement until it finishes; one admitted after
    /// the change reads it.
    #[test]
    fn a_pause_is_acknowledged_only_after_outputs_admitted_before_it_finish() {
        let pause = Arc::new(super::UserPause::default());
        let before = pause.admit();
        assert_eq!(pause.get(), (0, false));
        pause.change(true);
        assert!(!pause.drain(std::time::Duration::from_millis(20)));
        // Admitted after the change: it reads the pause.
        let after = pause.admit();
        assert_eq!(pause.get(), (1, true));
        drop(after);
        assert!(!pause.drain(std::time::Duration::from_millis(5)));
        drop(before);
        assert!(pause.drain(std::time::Duration::from_millis(5)));
        assert_eq!(pause.in_flight(), 0);
        // Every operation is a change, even one repeating the level; a
        // plain `set` of the same level is not.
        pause.change(true);
        assert_eq!(pause.get(), (2, true));
        pause.set(true);
        assert_eq!(pause.get(), (2, true));
    }

    use super::*;
    use std::collections::BTreeMap;
    use wayexpand_core::Config;

    /// A new private directory under the temporary directory, created
    /// exclusively (never one that already exists) with an unpredictable
    /// name and mode 0700 (WX-1229D-14).
    fn private_temp_root(label: &str) -> std::path::PathBuf {
        use std::hash::{BuildHasher, Hasher};
        use std::os::unix::fs::DirBuilderExt;
        loop {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
            );
            let path = std::env::temp_dir().join(format!("{label}-{:016x}", hasher.finish()));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("creating {}: {error}", path.display()),
            }
        }
    }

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
            libraries: HashMap::from([("work".into(), Some(work)), ("broken".into(), None)]),
            ..ProfileLibraries::default()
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

    /// WX-1229C-09: a rebuild keeps the validated library of every profile
    /// whose file did not change and loads only the changed one.
    #[test]
    fn a_rebuild_reuses_unchanged_profiles() {
        let root = private_temp_root("wayexpand-ibus-profile-reuse");
        private_dir(&root);
        let primary_path = root.join("expansions.toml");
        private_file(&primary_path, "");
        let profiles = root.join("profiles");
        private_dir(&profiles);
        private_file(
            &profiles.join("applications.toml"),
            "[applications]\n\"org.example.a\" = \"a\"\n\"org.example.b\" = \"b\"\n",
        );
        let library =
            |text: &str| format!("[[expansion]]\ntrigger = \";sig\"\nreplacement = \"{text}\"\n");
        private_file(&profiles.join("a.toml"), &library("A"));
        private_file(&profiles.join("b.toml"), &library("B v1"));
        let primary = validated(&library("Home"));
        let slot = Mutex::new(Arc::new(ProfileLibraries::default()));
        let telemetry = IbusTelemetry::new();
        let policy = OrganizationPolicy::default();
        let (mut last, mut built) = (None, None);
        let mut served = || {
            refresh(
                &slot,
                None,
                &primary_path,
                false,
                &policy,
                &telemetry,
                &mut last,
                &mut built,
            );
            let libraries = Arc::clone(&slot.lock().unwrap());
            let get = |name: &str| libraries.libraries.get(name).cloned().flatten().unwrap();
            (get("a"), get("b"))
        };
        let (a1, b1) = served();
        private_file(&profiles.join("b.toml"), &library("B v2 edited"));
        let (a2, b2) = served();
        assert!(Arc::ptr_eq(&a1, &a2), "unchanged profile was rebuilt");
        assert!(!Arc::ptr_eq(&b1, &b2), "changed profile was not rebuilt");
        let slot_now = Arc::clone(&slot.lock().unwrap());
        assert_eq!(
            replacement(slot_now.choose(Some("org.example.b"), &primary)).as_deref(),
            Some("B v2 edited")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// This process's resident memory, for the measurement below.
    fn resident_kib() -> u64 {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status.lines().find_map(|line| {
                    line.strip_prefix("VmRSS:")?
                        .trim()
                        .trim_end_matches(" kB")
                        .parse()
                        .ok()
                })
            })
            .unwrap_or(0)
    }

    /// WX-1229C-09: cost of one loader rebuild and of an unchanged poll
    /// for 1, 10, 50 and 100 assigned profiles of 50 snippets each, the
    /// resident memory while they are served, and that unassigned profiles
    /// are released (WX-1229D-14). Run with
    /// `cargo test -p wayexpand-backend-ibus --release loader_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement; prints timings"]
    fn loader_cost_by_profile_count() {
        for count in [1usize, 10, 50, 100] {
            let root = private_temp_root("wayexpand-ibus-profile-bench");
            private_dir(&root);
            let primary_path = root.join("expansions.toml");
            private_file(&primary_path, "");
            let profiles = root.join("profiles");
            private_dir(&profiles);
            let mut map = String::from("[applications]\n");
            for n in 0..count {
                map.push_str(&format!("\"org.example.app{n}\" = \"p{n}\"\n"));
                let mut library = String::new();
                for s in 0..50 {
                    library.push_str(&format!(
                        "[[expansion]]\ntrigger = \";t{s}x{n}\"\nreplacement = \"Profile {n} snippet {s}\"\n"
                    ));
                }
                private_file(&profiles.join(format!("p{n}.toml")), &library);
            }
            private_file(&profiles.join("applications.toml"), &map);
            let slot = Mutex::new(Arc::new(ProfileLibraries::default()));
            let telemetry = IbusTelemetry::new();
            let policy = OrganizationPolicy::default();
            let (mut last, mut built) = (None, None);
            let started = std::time::Instant::now();
            refresh(
                &slot,
                None,
                &primary_path,
                false,
                &policy,
                &telemetry,
                &mut last,
                &mut built,
            );
            let rebuild = started.elapsed();
            assert_eq!(slot.lock().unwrap().libraries.len(), count);
            let started = std::time::Instant::now();
            for _ in 0..10 {
                refresh(
                    &slot,
                    None,
                    &primary_path,
                    false,
                    &policy,
                    &telemetry,
                    &mut last,
                    &mut built,
                );
            }
            let poll = started.elapsed() / 10;
            private_file(
                &profiles.join("p0.toml"),
                "[[expansion]]\ntrigger = \";edited\"\nreplacement = \"Edited profile\"\n",
            );
            let started = std::time::Instant::now();
            refresh(
                &slot,
                None,
                &primary_path,
                false,
                &policy,
                &telemetry,
                &mut last,
                &mut built,
            );
            let one_edit = started.elapsed();
            let served_kib = resident_kib();
            // WX-1229D-14: profiles no longer assigned are released, not
            // kept by the reuse cache.
            let kept = Arc::downgrade(
                slot.lock().unwrap().libraries[&format!("p{}", count - 1)]
                    .as_ref()
                    .unwrap(),
            );
            private_file(&profiles.join("applications.toml"), "[applications]\n");
            refresh(
                &slot,
                None,
                &primary_path,
                false,
                &policy,
                &telemetry,
                &mut last,
                &mut built,
            );
            assert!(slot.lock().unwrap().libraries.is_empty());
            assert!(
                kept.upgrade().is_none(),
                "an unassigned profile stayed in memory"
            );
            eprintln!(
                "profiles={count:>3} rebuild={rebuild:?} one_profile_edited={one_edit:?} unchanged_poll={poll:?} resident_kib_while_served={served_kib} resident_kib_after_unassigning={}",
                resident_kib()
            );
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    /// WX-1229D-04: the primary and the profiles are published separately.
    /// A context that sees a newer primary before the profiles rebuilt for
    /// it pauses an assigned application instead of serving the profile
    /// with stale installation settings.
    #[test]
    fn profiles_built_for_another_primary_are_not_served() {
        let old_primary = validated("[settings]\nterminal_paste = 'off'\n");
        let new_primary = validated("[settings]\nterminal_paste = 'always'\n");
        let work = validated("[[expansion]]\ntrigger = ';w'\nreplacement = 'Work'\n");
        let mut libraries =
            ProfileLibraries::for_tests(&[("org.example.work", "work")], &[("work", Some(work))]);
        libraries.installation = Some(InstallationSettings::of(&old_primary.config().settings));
        // The factory published the new primary first: the old build of the
        // profile is not served with settings the user already changed.
        assert!(matches!(
            libraries.choose(Some("org.example.work"), &new_primary),
            ProfileChoice::Pause(ProfilePause::ProfileUnavailable)
        ));
        // Applications on the primary library are unaffected.
        assert!(matches!(
            libraries.choose(Some("org.example.mail"), &new_primary),
            ProfileChoice::Library { profile: None, .. }
        ));
        // Once the profiles are rebuilt for the new primary, it is served.
        libraries.installation = Some(InstallationSettings::of(&new_primary.config().settings));
        assert!(matches!(
            libraries.choose(Some("org.example.work"), &new_primary),
            ProfileChoice::Library {
                profile: Some(_),
                ..
            }
        ));
        assert!(matches!(
            libraries.choose(Some("org.example.work"), &old_primary),
            ProfileChoice::Pause(ProfilePause::ProfileUnavailable)
        ));
    }

    /// WX-1229C-05: a profile is served with the primary library's
    /// installation settings (Konsole assigned to a profile written before
    /// IBus terminal support was set up keeps that support), keeps its own
    /// library settings, and is rebuilt when the primary's installation
    /// settings change.
    #[test]
    fn profiles_inherit_the_primary_installation_settings() {
        let root = private_temp_root("wayexpand-ibus-profile-settings");
        private_dir(&root);
        let primary_path = root.join("expansions.toml");
        private_file(&primary_path, "");
        let profiles = root.join("profiles");
        private_dir(&profiles);
        private_file(
            &profiles.join("applications.toml"),
            "[applications]\n\"org.kde.konsole\" = \"old\"\n",
        );
        private_file(
            &profiles.join("old.toml"),
            "[settings]\nibus_terminal_preedit = false\nmax_buffer_chars = 96\n[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Old\"\n",
        );
        let primary_slot = Mutex::new(validated(
            "[settings]\nibus_terminal_preedit = true\nmax_buffer_chars = 64\n[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Home\"\n",
        ));
        let slot = Mutex::new(Arc::new(ProfileLibraries::default()));
        let telemetry = IbusTelemetry::new();
        let policy = OrganizationPolicy::default();
        let (mut last, mut built) = (None, None);
        let mut served = || {
            refresh(
                &slot,
                Some(&primary_slot),
                &primary_path,
                false,
                &policy,
                &telemetry,
                &mut last,
                &mut built,
            );
            let primary = Arc::clone(&primary_slot.lock().unwrap());
            match slot
                .lock()
                .unwrap()
                .choose(Some("org.kde.konsole"), &primary)
            {
                ProfileChoice::Library { validated, .. } => validated,
                ProfileChoice::Pause(pause) => panic!("paused: {pause:?}"),
            }
        };

        let library = served();
        assert!(library.config().settings.ibus_terminal_preedit);
        assert_eq!(library.config().settings.max_buffer_chars, 96);

        // The primary reloads with terminal support off: the profile is
        // rebuilt with it although no profile file changed.
        *primary_slot.lock().unwrap() = validated(
            "[settings]\nibus_terminal_preedit = false\n[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Home\"\n",
        );
        let library = served();
        assert!(!library.config().settings.ibus_terminal_preedit);
        assert_eq!(library.config().settings.max_buffer_chars, 96);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The loader builds assigned profiles from their files, rebuilds one
    /// WX-1231G-01: profiles bound to another library are never served
    /// for this one, which is served alone (its own snippets, no pause);
    /// an unbound directory with another snippet library beside it is
    /// served as before.
    #[test]
    fn another_librarys_profiles_are_never_served() {
        let root = private_temp_root("wayexpand-ibus-profile-owner");
        private_dir(&root);
        let primary_path = root.join("b.toml");
        private_file(&primary_path, "");
        let profiles = root.join("profiles");
        private_dir(&profiles);
        private_file(
            &profiles.join("applications.toml"),
            "[applications]\n\"org.example.work\" = \"work\"\n",
        );
        private_file(
            &profiles.join("work.toml"),
            "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Work\"\n",
        );
        let primary = validated("[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Home\"\n");
        let policy = OrganizationPolicy::default();
        let telemetry = IbusTelemetry::new();
        let choose = |marker: &str| {
            private_file(&profiles.join("active"), marker);
            let slot = Mutex::new(Arc::new(ProfileLibraries::default()));
            let (mut last, mut built) = (None, None);
            refresh(
                &slot,
                None,
                &primary_path,
                false,
                &policy,
                &telemetry,
                &mut last,
                &mut built,
            );
            let libraries = Arc::clone(&slot.lock().unwrap());
            libraries.choose(Some("org.example.work"), &primary)
        };
        let owned = "wayexpand-profile-active 1\nowner=b.toml\nprofile=\n";
        assert_eq!(replacement(choose(owned)).as_deref(), Some("Work"));
        let foreign = "wayexpand-profile-active 1\nowner=expansions.toml\nprofile=\n";
        assert_eq!(replacement(choose(foreign)).as_deref(), Some("Home"));
        // Unbound (legacy marker) beside another snippet library: served
        // as an older release served it, never paused everywhere.
        private_file(
            &root.join("expansions.toml"),
            "[[expansion]]\ntrigger = \";x\"\nreplacement = \"X\"\n",
        );
        assert_eq!(replacement(choose("work")).as_deref(), Some("Work"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Filesystem clocks can be coarse (4 ms on some kernels), so a chmod
    /// right after another can leave the change time as it was. The stamp
    /// must differ even then, or a repaired profile would stay paused.
    #[test]
    fn permission_changes_within_one_clock_tick_are_followed() {
        use std::os::unix::fs::PermissionsExt;
        let root = private_temp_root("wayexpand-ibus-stamp");
        private_dir(&root);
        let primary_path = root.join("expansions.toml");
        private_file(&primary_path, "");
        let profiles = root.join("profiles");
        private_dir(&profiles);
        let assignments = profiles.join("applications.toml");
        private_file(
            &assignments,
            "[applications]\n\"org.example.work\" = \"work\"\n",
        );
        let work = profiles.join("work.toml");
        private_file(
            &work,
            "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Work\"\n",
        );
        let primary = validated("[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Home\"\n");
        let slot = Mutex::new(Arc::new(ProfileLibraries::default()));
        let telemetry = IbusTelemetry::new();
        let policy = OrganizationPolicy::default();
        let (mut last, mut built) = (None, None);
        ONE_CLOCK_TICK.set(true);
        let mut served = || {
            refresh(
                &slot,
                None,
                &primary_path,
                false,
                &policy,
                &telemetry,
                &mut last,
                &mut built,
            );
            let libraries = Arc::clone(&slot.lock().unwrap());
            replacement(libraries.choose(Some("org.example.work"), &primary))
        };
        let set_mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        assert_eq!(served().as_deref(), Some("Work"));
        for _ in 0..3 {
            // Insecure: paused at once, not served from what was loaded.
            set_mode(&work, 0o666);
            assert_eq!(served(), None);
            assert_eq!(served(), None);
            set_mode(&work, 0o600);
            assert_eq!(served().as_deref(), Some("Work"));
        }
        // The assignment file and its directory: refused, then repaired.
        for (path, insecure, private) in [(&assignments, 0o666, 0o600), (&profiles, 0o777, 0o700)] {
            set_mode(path, insecure);
            served();
            assert!(telemetry
                .snapshot()
                .application_profiles
                .unwrap()
                .assignments_error
                .is_some());
            set_mode(path, private);
            assert_eq!(served().as_deref(), Some("Work"));
            assert!(telemetry
                .snapshot()
                .application_profiles
                .unwrap()
                .assignments_error
                .is_none());
        }
        ONE_CLOCK_TICK.set(false);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The loader serves an assigned profile, serves the new library
    /// when it changes, pauses an application whose profile cannot load,
    /// and keeps the last valid assignments when the file is rejected.
    #[test]
    fn the_loader_follows_profile_edits_and_fails_closed() {
        let root = private_temp_root("wayexpand-ibus-profiles");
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
                None,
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

        // A permission repair alone (same content and modification time)
        // is picked up: the insecure profile pauses, the repaired one loads.
        let work = profiles.join("work.toml");
        std::fs::set_permissions(&work, std::os::unix::fs::PermissionsExt::from_mode(0o644))
            .unwrap();
        let libraries = refresh_now();
        assert!(matches!(
            libraries.choose(Some("org.example.work"), &primary),
            ProfileChoice::Pause(ProfilePause::ProfileUnavailable)
        ));
        std::fs::set_permissions(&work, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
        let libraries = refresh_now();
        assert_eq!(
            replacement(libraries.choose(Some("org.example.work"), &primary)).as_deref(),
            Some("Work v2 longer")
        );

        // WX-1230F-07: a profile replaced by a link to a valid library is
        // refused and its applications pause (fail closed); the link's
        // target is never served. Replacing it with a real file serves it.
        // The target is kept out of the library's directory, where another
        // snippet library would leave the profiles' owner unattributed.
        std::fs::create_dir(root.join("elsewhere")).unwrap();
        let target = root.join("elsewhere/work-target.toml");
        private_file(
            &target,
            "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Linked v1\"\n",
        );
        std::fs::remove_file(&work).unwrap();
        std::os::unix::fs::symlink(&target, &work).unwrap();
        let libraries = refresh_now();
        assert!(matches!(
            libraries.choose(Some("org.example.work"), &primary),
            ProfileChoice::Pause(ProfilePause::ProfileUnavailable)
        ));
        std::fs::remove_file(&work).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        private_file(
            &work,
            "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Real v3\"\n",
        );
        let libraries = refresh_now();
        assert_eq!(
            replacement(libraries.choose(Some("org.example.work"), &primary)).as_deref(),
            Some("Real v3")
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
            None,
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

    /// A repair that changes no file stamp (here the profile directory's
    /// mode) still clears a cached assignment failure.
    #[test]
    fn repairing_the_profile_directory_clears_the_pause() {
        let root = private_temp_root("wayexpand-ibus-profile-dir");
        private_dir(&root);
        let primary_path = root.join("expansions.toml");
        private_file(&primary_path, "");
        let profiles = root.join("profiles");
        private_dir(&profiles);
        std::fs::set_permissions(
            &profiles,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let slot = Mutex::new(Arc::new(ProfileLibraries::default()));
        let telemetry = IbusTelemetry::new();
        let policy = OrganizationPolicy::default();
        let (mut last, mut built) = (None, None);
        let mut refresh_now = || {
            refresh(
                &slot,
                None,
                &primary_path,
                false,
                &policy,
                &telemetry,
                &mut last,
                &mut built,
            );
            Arc::clone(&slot.lock().unwrap())
        };
        assert!(refresh_now().assignments_unavailable);
        std::fs::set_permissions(
            &profiles,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        assert!(!refresh_now().assignments_unavailable);
        assert!(telemetry
            .snapshot()
            .application_profiles
            .unwrap()
            .assignments_error
            .is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// WX-1229B-03: sources changed between a build and its check (here at
    /// an exact point, through the hook) are never published as built.
    #[test]
    fn only_a_coherent_generation_is_published() {
        let root = private_temp_root("wayexpand-ibus-profile-generation");
        private_dir(&root);
        let primary_path = root.join("expansions.toml");
        private_file(&primary_path, "");
        let profiles = root.join("profiles");
        private_dir(&profiles);
        let assignments = profiles.join("applications.toml");
        private_file(
            &assignments,
            "[applications]\n\"org.example.app\" = \"work\"\n",
        );
        let profile = |name: &str, text: &str| {
            private_file(
                &profiles.join(format!("{name}.toml")),
                &format!("[[expansion]]\ntrigger = \";sig\"\nreplacement = \"{text}\"\n"),
            );
        };
        profile("work", "Work");
        profile("mail", "Mail");
        let primary = validated("[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Home\"\n");
        let slot = Mutex::new(Arc::new(ProfileLibraries::default()));
        let telemetry = IbusTelemetry::new();
        let policy = OrganizationPolicy::default();
        let (mut last, mut built) = (None, None);
        let app = |slot: &Mutex<Arc<ProfileLibraries>>| {
            replacement(
                slot.lock()
                    .unwrap()
                    .choose(Some("org.example.app"), &primary),
            )
        };

        // The assignment moves to another profile right after the first
        // build: that build (for `work`) is discarded, the next attempt
        // reads the new assignment and publishes `mail`.
        refresh_with(
            &slot,
            None,
            &primary_path,
            false,
            &policy,
            &telemetry,
            &mut last,
            &mut built,
            &mut |attempt| {
                if attempt == 0 {
                    private_file(
                        &assignments,
                        "[applications]\n\"org.example.app\" = \"mail\"\n",
                    );
                }
            },
        );
        assert_eq!(app(&slot).as_deref(), Some("Mail"));
        let first_generation = slot.lock().unwrap().generation;
        assert!(built.is_some());

        // A profile that changes after every build never settles: nothing
        // built is served, every context pauses, and nothing is recorded.
        profile("mail", "Mail edit 0");
        let mut edits = 0;
        refresh_with(
            &slot,
            None,
            &primary_path,
            false,
            &policy,
            &telemetry,
            &mut last,
            &mut built,
            &mut |_| {
                edits += 1;
                profile("mail", &format!("Mail edit {edits} {}", "x".repeat(edits)));
            },
        );
        assert_eq!(edits, BUILD_ATTEMPTS);
        assert!(matches!(
            slot.lock()
                .unwrap()
                .choose(Some("org.example.app"), &primary),
            ProfileChoice::Pause(ProfilePause::ProfileUnavailable)
        ));
        let status = telemetry.snapshot().application_profiles.unwrap();
        assert!(status.sources_unsettled);
        assert!(built.is_none());

        // Once the files settle, the next poll publishes a newer generation.
        refresh(
            &slot,
            None,
            &primary_path,
            false,
            &policy,
            &telemetry,
            &mut last,
            &mut built,
        );
        assert_eq!(
            app(&slot).as_deref(),
            Some(format!("Mail edit {edits} {}", "x".repeat(edits)).as_str())
        );
        assert!(slot.lock().unwrap().generation > first_generation);
        assert!(
            !telemetry
                .snapshot()
                .application_profiles
                .unwrap()
                .sources_unsettled
        );

        // A rejected assignment file served from the last valid one is a
        // settled state, not an endless change.
        private_file(
            &assignments,
            "[applications]\n\"org.example.app\" = \"Not Valid\"\n",
        );
        refresh(
            &slot,
            None,
            &primary_path,
            false,
            &policy,
            &telemetry,
            &mut last,
            &mut built,
        );
        assert!(app(&slot).is_some());
        assert!(built.is_some());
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

    /// WX-1229B-04: output is emitted only by an adapter serving the latest
    /// published generation; applying a new generation switches the
    /// library (which drops the old library's pending results).
    #[test]
    fn output_waits_for_the_latest_profile_generation() {
        let (mut assigned, primary) = libraries();
        let routing = ProfileRouting::new(Arc::new(Mutex::new(Arc::clone(&primary))));
        let adapter = Mutex::new(super::super::IbusEngineAdapter::new(
            wayexpand_core::ExpansionEngine::from_validated(Arc::clone(&primary)),
        ));
        adapter
            .lock()
            .unwrap()
            .engine
            .process(wayexpand_core::InputEvent::WindowChanged(Some(
                wayexpand_core::WindowContext {
                    app_id: Some("org.example.work".into()),
                    title: None,
                    instance_id: None,
                },
            )));
        *routing.libraries.lock().unwrap() = Arc::new(ProfileLibraries {
            generation: 1,
            ..ProfileLibraries::default()
        });
        assert!(routing.apply(&adapter, |_| {}));
        assert!(routing.adapter_is_current(&adapter.lock().unwrap()));
        assert_eq!(adapter.lock().unwrap().active_profile(), None);

        // The assignment to `work` is published while no key arrives.
        assigned.generation = 2;
        *routing.libraries.lock().unwrap() = Arc::new(assigned);
        assert!(!routing.adapter_is_current(&adapter.lock().unwrap()));
        assert!(routing.apply(&adapter, |_| {}));
        assert!(routing.adapter_is_current(&adapter.lock().unwrap()));
        assert_eq!(adapter.lock().unwrap().active_profile(), Some("work"));

        // A publication in progress counts as not current.
        let publishing = routing.libraries.lock().unwrap();
        assert!(!routing.adapter_is_current(&adapter.lock().unwrap()));
        drop(publishing);
    }
}
