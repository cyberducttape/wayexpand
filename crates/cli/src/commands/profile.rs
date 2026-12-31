//! Named, local configuration profiles.

use super::Args;
use crate::*;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;

/// Manage named offline workspaces as independently validated full libraries.
/// Switching atomically replaces the active primary config; shared fleet
/// layers remain attached to the config directory and are validated normally.
pub(crate) fn profile_command(args: Args) -> Result<()> {
    profile_command_with(args)
}

fn profile_command_with(mut args: impl Iterator<Item = String>) -> Result<()> {
    const USAGE: &str = "usage: wayexpand profile list [config]\n       wayexpand profile create <name> [config]\n       wayexpand profile switch <name> [config]\n       wayexpand profile remove <name> [config]\n       wayexpand profile assign-app <app-id> <profile> [config]\n       wayexpand profile unassign-app <app-id> [config]\n       wayexpand profile reset-assignments [--yes] [config]";
    let action = args.next().ok_or_else(|| usage_error(USAGE))?;
    if action == "reset-assignments" {
        let mut assume_yes = false;
        let mut config_path = None;
        for argument in args.by_ref() {
            if argument == "--yes" {
                assume_yes = true;
            } else if config_path.is_none() {
                config_path = Some(crate::args::config_path_arg(argument)?);
            } else {
                usage_bail!("{USAGE}");
            }
        }
        return reset_assignments(&config_path.unwrap_or_else(default_config_path), assume_yes);
    }
    if matches!(action.as_str(), "assign-app" | "unassign-app") {
        let app_id = args.next().ok_or_else(|| usage_error(USAGE))?;
        let profile = (action == "assign-app").then(|| args.next()).flatten();
        if action == "assign-app" && profile.is_none() {
            usage_bail!("{USAGE}");
        }
        let config_path = args
            .next()
            .map(crate::args::config_path_arg)
            .transpose()?
            .unwrap_or_else(default_config_path);
        if args.next().is_some() {
            usage_bail!("{USAGE}");
        }
        update_app_profile_assignment(&config_path, &app_id, profile.as_deref())?;
        return Ok(());
    }
    let name = if action == "list" { None } else { args.next() };
    if action != "list" && name.is_none() {
        usage_bail!("{USAGE}");
    }
    let config_path = args
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    if args.next().is_some() {
        usage_bail!("{USAGE}");
    }
    let root = config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("profiles");
    // Listing only inspects (WX-1230-09): it never creates the directory
    // or repairs its permissions, as the commands that change profiles do.
    // Only a missing directory counts as no profiles; any other failure to
    // inspect it is reported, never taken for absence (WX-1230B-09).
    let root_present = match std::fs::symlink_metadata(&root) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(config_error(format!(
                "the profile directory {} could not be inspected: {error}",
                root.display()
            )))
        }
    };
    if action != "list" {
        prepare_profile_root(&root)?;
    } else if root_present {
        validate_profile_root(&root)?;
    }
    // WX-1229C-03: create, switch and remove check and write under one
    // hold on the profiles directory; the state below is read under it.
    let _profiles_lock = if action == "list" {
        None
    } else {
        Some(lock_profiles(&root)?)
    };
    let active_path = root.join("active");
    if action != "list" {
        if let Some(name) = repair_reserved_active_marker(&active_path)? {
            reserved_marker_note(&name);
        }
    }
    let active = read_profile_active(&active_path)?;
    let assignments_path = root.join("applications.toml");
    let assignments = if action == "list" && !root_present {
        wayexpand_core::ProfileAssignments::default()
    } else {
        wayexpand_core::ProfileAssignments::load(&assignments_path)
            .map_err(|error| assignment_error(&assignments_path, &error))?
    };
    match action.as_str() {
        "list" => {
            if !root_present {
                println!("No profiles yet. Create one with `wayexpand profile create personal`.");
                return Ok(());
            }
            for entry in std::fs::read_dir(&root)
                .map_err(|error| config_error(format!("could not list profiles: {error}")))?
            {
                let entry = entry.map_err(|error| {
                    config_error(format!("could not read profile entry: {error}"))
                })?;
                let path = entry.path();
                // Profiles only: never applications.toml (the assignment
                // map) or a file whose name no profile can have.
                if wayexpand_core::is_profile_library_file(&path) {
                    let Some(profile) = path.file_stem().and_then(|value| value.to_str()) else {
                        continue;
                    };
                    let state = match profile_member_exists(&path)
                        .ok()
                        .filter(|exists| *exists)
                        .and_then(|_| Config::load_read_only(&path).ok())
                    {
                        None => "invalid",
                        Some(loaded) => match wayexpand_core::FleetConfig::validate_library(
                            loaded.config,
                            config_path.parent().unwrap_or_else(|| Path::new(".")),
                        ) {
                            Ok(()) => "valid",
                            Err(_) => "invalid",
                        },
                    };
                    println!(
                        "{}{} [{state}]",
                        if active.as_deref() == Some(profile) {
                            "* "
                        } else {
                            "  "
                        },
                        profile
                    );
                }
            }
            for (app_id, profile) in &assignments.applications {
                println!("  {app_id} -> {profile}");
            }
        }
        "create" => {
            let name = name.as_deref().unwrap();
            validate_profile_name(name)?;
            prepare_profile_root(&root)?;
            let target = root.join(format!("{name}.toml"));
            match std::fs::symlink_metadata(&target) {
                Ok(_) => bail!("profile {name} already exists"),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(config_error(format!(
                        "could not inspect profile destination: {error}"
                    )))
                }
            }
            let current = Config::load_versioned(&config_path)
                .map_err(|error| config_load_error(&config_path, error))?;
            Config::validate_library_files(&config_path).map_err(|error| {
                config_error(format!(
                    "current library is invalid: {}",
                    error.safe_summary()
                ))
            })?;
            // WX-1229D-07: `create` saves the current library as the new
            // profile and makes it active. The previously active profile
            // first gets the current library too, as `switch` does, so edits
            // made since it was activated stay with it. A failure before
            // the marker is written leaves the previous profile active.
            if let Some(previous) = active.as_deref() {
                checkpoint_profile(&root, previous, current.source())?;
            }
            Config::save_atomic_text(&target, current.source()).map_err(|error| {
                config_error(format!("could not save profile: {}", error.safe_summary()))
            })?;
            write_profile_active(&active_path, name)?;
            println!("created and activated profile {name}");
        }
        "switch" => {
            let name = name.as_deref().unwrap();
            validate_profile_name(name)?;
            if active.as_deref() == Some(name) {
                // The current library is this profile's live copy; loading
                // its last checkpoint would discard edits made since
                // (WX-1229D-07).
                println!("profile {name} is already active");
                return Ok(());
            }
            let target = root.join(format!("{name}.toml"));
            if !profile_member_exists(&target)? {
                bail!("profile {name} does not exist");
            }
            let selected = Config::load_read_only(&target)
                .map_err(|error| config_load_error(&target, error))?;
            let current = Config::load_versioned(&config_path)
                .map_err(|error| config_load_error(&config_path, error))?;
            // WX-1229C-05: the installation settings `wayexpand setup` chose
            // stay; the profile brings its snippets and library settings.
            let selected = wayexpand_core::InstallationSettings::carry_into(&selected, &current)
                .map_err(|error| {
                    config_error(format!(
                        "profile library is invalid: {}",
                        error.safe_summary()
                    ))
                })?;
            wayexpand_core::FleetConfig::validate_library(
                selected.config.clone(),
                config_path.parent().unwrap_or_else(|| Path::new(".")),
            )
            .map_err(|error| {
                config_error(format!(
                    "profile library is invalid: {}",
                    error.safe_summary()
                ))
            })?;
            ensure_profile_loads_with_layers(&config_path, &current, &selected)?;
            if let Some(active_profile) = active.as_deref() {
                checkpoint_profile(&root, active_profile, current.source())?;
            }
            let activated =
                activate_profile_text(&config_path, selected.source(), &current.revision)?;
            if let Err(error) = write_profile_active(&active_path, name) {
                // Put the library back only if nothing replaced the profile
                // just written, and say so when it could not be put back.
                let restored = Config::save_atomic_text_if_revision_matches(
                    &config_path,
                    current.source(),
                    &activated,
                );
                let marker = match active.as_deref() {
                    Some(previous_profile) => write_profile_active(&active_path, previous_profile),
                    None => match std::fs::remove_file(&active_path) {
                        Ok(()) => Ok(()),
                        Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(other) => Err(other.into()),
                    },
                };
                return Err(profile_rollback_error(error, restored, marker, name));
            }
            let same_as_default = std::fs::canonicalize(&config_path)
                .ok()
                .zip(std::fs::canonicalize(default_config_path()).ok())
                .is_some_and(|(selected, default)| selected == default);
            if same_as_default {
                if let Err(error) = wayexpand_core::DaemonClient::from_environment()
                    .and_then(|client| client.execute(wayexpand_core::DaemonOperation::Reload))
                {
                    eprintln!("warning: profile is active, but the daemon did not confirm a reload: {error}");
                }
            }
            println!("activated profile {name}");
        }
        "remove" => {
            let name = name.as_deref().unwrap();
            validate_profile_name(name)?;
            if active.as_deref() == Some(name) {
                bail!("cannot remove the active profile; switch to another profile first");
            }
            if assignments
                .applications
                .values()
                .any(|profile| profile == name)
            {
                bail!("cannot remove profile {name}; unassign its applications first");
            }
            let target = root.join(format!("{name}.toml"));
            let metadata = std::fs::symlink_metadata(&target)
                .map_err(|error| config_error(format!("could not inspect profile: {error}")))?;
            if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {
                bail!("profile path must be a regular file");
            }
            std::fs::remove_file(&target)
                .map_err(|error| config_error(format!("could not remove profile: {error}")))?;
            println!("removed profile {name}");
        }
        _ => usage_bail!("{USAGE}"),
    }
    Ok(())
}

fn update_app_profile_assignment(
    config_path: &Path,
    app_id: &str,
    profile: Option<&str>,
) -> Result<()> {
    let root = config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("profiles");
    prepare_profile_root(&root)?;
    // WX-1229C-03: the profile must still exist when the assignment is
    // committed; `profile remove` takes the same hold.
    let _profiles_lock = lock_profiles(&root)?;
    let assignments_path = root.join("applications.toml");
    let normalized_app = wayexpand_core::ProfileAssignments::normalize_application_id(app_id)
        .map_err(|error| config_error(error.to_string()))?;
    if let Some(name) = profile {
        validate_profile_name(name)?;
        let profile_path = root.join(format!("{name}.toml"));
        if !profile_member_exists(&profile_path)? {
            bail!("profile {name} does not exist");
        }
        let config = Config::load_read_only(&profile_path)
            .map_err(|error| config_load_error(&profile_path, error))?;
        wayexpand_core::FleetConfig::validate_library(
            config.config.clone(),
            config_path.parent().unwrap_or_else(|| Path::new(".")),
        )
        .map_err(|error| {
            config_error(format!(
                "profile library is invalid: {}",
                error.safe_summary()
            ))
        })?;
        let current = Config::load_read_only(config_path)
            .map_err(|error| config_load_error(config_path, error))?;
        ensure_profile_loads_with_layers(config_path, &current, &config)?;
    }
    // One serialized read-modify-write: a concurrent assignment (another
    // CLI run, or the GUI, which runs this command) is applied after this
    // one instead of being overwritten (WX-1229-09).
    let removed = wayexpand_core::ProfileAssignments::update(&assignments_path, |assignments| {
        Ok(match profile {
            Some(name) => {
                assignments
                    .applications
                    .insert(normalized_app.clone(), name.to_owned());
                true
            }
            None => assignments.applications.remove(&normalized_app).is_some(),
        })
    })
    .map_err(|error| assignment_error(&assignments_path, &error))?;
    match profile {
        Some(name) => println!(
            "assigned application {} to profile {name}",
            app_id.to_ascii_lowercase()
        ),
        None if removed => println!(
            "removed profile assignment for {}",
            app_id.to_ascii_lowercase()
        ),
        None => bail!("application {} has no profile assignment", app_id),
    }
    let using_default_config = std::fs::canonicalize(config_path)
        .ok()
        .zip(std::fs::canonicalize(default_config_path()).ok())
        .is_some_and(|(selected, default)| selected == default);
    if using_default_config {
        if let Err(error) = wayexpand_core::DaemonClient::from_environment()
            .and_then(|client| client.execute(wayexpand_core::DaemonOperation::Reload))
        {
            eprintln!("warning: application profile assignment was saved, but the daemon did not confirm a reload: {error}");
        }
        if profile.is_some() {
            if let Ok(status) =
                wayexpand_core::DaemonClient::from_environment().and_then(|client| client.status())
            {
                if let Some(warning) = application_identity_warning(&status) {
                    eprintln!("warning: {warning}");
                }
            }
        }
    }
    Ok(())
}

/// An assignment error with a way out that does not need the file to load
/// (WX-1229B-06).
fn assignment_error(path: &Path, error: &wayexpand_core::ProfileAssignmentsError) -> anyhow::Error {
    let hint = match wayexpand_core::ProfileAssignments::recovery(path) {
        wayexpand_core::AssignmentRecovery::RepairDirectory(repair)
        | wayexpand_core::AssignmentRecovery::RepairPermissions(repair) => format!("; to repair it, {repair}"),
        wayexpand_core::AssignmentRecovery::SetAside(_) => "; fix the file by hand, or run `wayexpand profile reset-assignments` to move it aside (it is kept) and start with no assignments".to_owned(),
        wayexpand_core::AssignmentRecovery::Missing | wayexpand_core::AssignmentRecovery::Valid => {
            String::new()
        }
    };
    // A local terminal of the file's owner: the parse detail (it can name
    // applications and profiles, never snippets) says what to fix by hand.
    // Shared status and readiness output keep `safe_summary()`.
    let summary = match error {
        wayexpand_core::ProfileAssignmentsError::Invalid(detail) => {
            format!("profile assignments are invalid: {detail}")
        }
        _ => error.safe_summary(),
    };
    config_error(format!("{summary}{hint}"))
}

/// `profile reset-assignments`: recover from an assignment file that cannot
/// be loaded, without loading it. A valid file is left alone; a file with
/// the wrong owner or mode, or an insecure directory, gets the exact repair
/// instead of being moved; an unusable file is moved aside (never deleted)
/// after confirmation.
fn reset_assignments(config_path: &Path, assume_yes: bool) -> Result<()> {
    use wayexpand_core::AssignmentRecovery;
    let path = wayexpand_core::profile_assignments_path(config_path);
    // An earlier, interrupted recovery may have moved the file aside but
    // left the marker naming the reserved profile (WX-1229D-03).
    let repair_marker = || -> Result<bool> {
        let Some(root) = path.parent().filter(|root| root.exists()) else {
            return Ok(false);
        };
        let _profiles_lock = lock_profiles(root)?;
        let repaired = repair_reserved_active_marker(&path.with_file_name("active"))?;
        if let Some(name) = &repaired {
            reserved_marker_note(name);
        }
        Ok(repaired.is_some())
    };
    match wayexpand_core::ProfileAssignments::recovery(&path) {
        AssignmentRecovery::Missing => {
            if !repair_marker()? {
                println!("There is no profile assignment file; nothing to reset.");
            }
            Ok(())
        }
        AssignmentRecovery::Valid => {
            repair_marker()?;
            println!("The profile assignment file is valid; change it with `wayexpand profile assign-app` or `unassign-app`.");
            Ok(())
        }
        AssignmentRecovery::RepairDirectory(repair)
        | AssignmentRecovery::RepairPermissions(repair) => {
            bail!("the profile assignment file was not moved: {repair}")
        }
        AssignmentRecovery::SetAside(reason) => {
            // The owner's own terminal: the parse detail says what is wrong
            // (the shareable summary only points back to this command).
            let reason = match wayexpand_core::ProfileAssignments::load(&path) {
                Err(wayexpand_core::ProfileAssignmentsError::Invalid(detail)) => {
                    format!("it is invalid: {detail}")
                }
                _ => reason,
            };
            println!("The profile assignment file cannot be used: {reason}.");
            println!("Resetting moves it aside (it is kept beside the original) and leaves no application assigned to a profile.");
            if !assume_yes {
                if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                    bail!("rerun with --yes to move the assignment file aside");
                }
                if !prompt_yes_no("Move it aside? [y/N] ", false)? {
                    bail!("reset cancelled; nothing was changed");
                }
            }
            let _profiles_lock = lock_profiles(path.parent().unwrap_or_else(|| Path::new(".")))?;
            let backup = wayexpand_core::ProfileAssignments::set_aside(&path)
                .map_err(|error| config_error(error.safe_summary()))?;
            println!("Moved the assignment file to {}.", backup.display());
            // The assignment file is already moved: a marker that cannot be
            // read must not stop the reload below, or matching stays paused.
            match repair_reserved_active_marker(&path.with_file_name("active")) {
                Ok(Some(name)) => reserved_marker_note(&name),
                Ok(None) => {}
                Err(error) => {
                    eprintln!("warning: the active-profile marker was not checked: {error}")
                }
            }
            // An older version let `profile create applications` write a
            // snippet library here; its snippets are kept in the backup.
            if wayexpand_core::ProfileAssignments::holds_snippet_library(&backup) {
                println!("It holds snippets or hotkeys: it was a profile named `applications`, a name now reserved. To keep using it, copy it to {} and assign applications to that profile.", path.with_file_name("<new-name>.toml").display());
            }
            let using_default_config = std::fs::canonicalize(config_path)
                .ok()
                .zip(std::fs::canonicalize(default_config_path()).ok())
                .is_some_and(|(selected, default)| selected == default);
            if using_default_config {
                if let Err(error) = wayexpand_core::DaemonClient::from_environment()
                    .and_then(|client| client.execute(wayexpand_core::DaemonOperation::Reload))
                {
                    eprintln!("warning: the daemon did not confirm a reload: {error}");
                }
            }
            Ok(())
        }
    }
}

/// What to tell the user when the running daemon cannot pick profiles by
/// application. While any assignment exists, an unidentified application
/// pauses matching rather than getting the base library (WX-1229-02), so a
/// route without window identity would stop expanding everywhere.
fn application_identity_warning(status: &str) -> Option<&'static str> {
    let field = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
    };
    if field("source") == Some("stdin") {
        // The control-only companion reports `stdin` (see `RouteOverlap`):
        // on the IBus route the engine picks profiles; this daemon only
        // types quick inserts and hotkeys.
        return Some(
            "on the IBus route the engine applies application profiles; run `wayexpand ibus status` and check `application-profiles`, since a field whose application cannot be identified pauses matching",
        );
    }
    (field("window_tracker_connected") != Some("true")).then_some(
        "the running daemon has no window tracking, so it cannot tell which application is focused; while any assignment exists, matching pauses in every window. Run `wayexpand doctor` to set up window tracking, or remove the assignment with `wayexpand profile unassign-app`",
    )
}

/// Write a profile's library over the active one, only if the active one
/// still holds `expected`, the revision just checkpointed. An edit saved
/// since it was read (by the GUI or an editor) would otherwise be lost, in
/// neither the library nor the checkpoint.
/// The error for a switch whose active-profile marker could not be
/// written. The library and marker are put back; when either cannot be, the
/// error says which state was left, so the user is never told the switch
/// was undone when it was not.
fn profile_rollback_error(
    error: anyhow::Error,
    restored: std::result::Result<wayexpand_core::ConfigRevision, wayexpand_core::ConfigError>,
    marker: Result<()>,
    name: &str,
) -> anyhow::Error {
    let library = match restored {
        Ok(_) => None,
        Err(wayexpand_core::ConfigError::RevisionConflict) => Some(format!(
            "the library was edited after profile {name} was activated, so it was left as edited (it is not the previous library)"
        )),
        Err(other) => Some(format!(
            "the previous library could not be put back ({}); the library now holds profile {name}",
            other.safe_summary()
        )),
    };
    let marker = marker
        .err()
        .map(|marker| format!("the active-profile marker could not be restored ({marker:#})"));
    match (library, marker) {
        (None, None) => error.context("the profile switch was undone"),
        (library, marker) => {
            let left: Vec<String> = library.into_iter().chain(marker).collect();
            error.context(format!(
                "the profile switch could not be fully undone: {}; run `wayexpand profile list` and switch again",
                left.join("; ")
            ))
        }
    }
}

fn activate_profile_text(
    config_path: &Path,
    text: &str,
    expected: &wayexpand_core::ConfigRevision,
) -> Result<wayexpand_core::ConfigRevision> {
    Config::save_atomic_text_if_revision_matches(config_path, text, expected).map_err(|error| {
        match error {
            wayexpand_core::ConfigError::RevisionConflict => config_error(
                "the library changed while the profile was being switched; nothing was activated, run the switch again",
            ),
            error => config_error(format!(
                "could not activate profile: {}",
                error.safe_summary()
            )),
        }
    })
}

/// Refuse a profile the daemon could not serve. The daemon merges the same
/// snippet layers (installed packs, organization snippets, `snippets.d`)
/// on top of a profile as on top of the default library, and a trigger
/// defined in two of them stops it loading; `validate_library` checks only
/// `snippets.d`. A failure the current library already has in exactly the
/// same way (an unrelated broken layer) does not block the profile.
fn ensure_profile_loads_with_layers(
    config_path: &Path,
    current: &wayexpand_core::LoadedConfig,
    profile: &wayexpand_core::LoadedConfig,
) -> Result<()> {
    if !wayexpand_core::serves_standard_layers(config_path) {
        return Ok(());
    }
    let policy = crate::doctor::policy::load_policy()?;
    let library = |loaded: &wayexpand_core::LoadedConfig| {
        wayexpand_core::EffectiveLibrary::with_primary(
            config_path,
            &policy,
            loaded.config.clone(),
            loaded.source(),
        )
    };
    match wayexpand_core::candidate_regresses(&library(current), library(profile)) {
        None => Ok(()),
        Some(error) => Err(config_error(format!(
            "the profile would not load with the other snippet layers: {}",
            error.safe_summary()
        ))),
    }
}

/// The core's one profile-name rule (reserved names included), so the CLI,
/// the GUI (which runs these commands), the daemon and the IBus engine
/// agree on what a profile is.
fn validate_profile_name(name: &str) -> Result<()> {
    if let Some(problem) = wayexpand_core::profile_name_problem(name) {
        bail!("{problem}");
    }
    Ok(())
}

/// The checks of [`prepare_profile_root`] without creating or repairing
/// anything, for read-only inspection: a real directory of this user that
/// only this user can use.
fn validate_profile_root(root: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(root)
        .map_err(|error| config_error(format!("could not inspect profiles directory: {error}")))?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        bail!("profiles path must be a real directory owned by the current user");
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(config_error(format!(
            "the profiles directory {} can be used by other users; run `chmod 700 {}` (any `wayexpand profile` change also secures it), then list again",
            root.display(),
            root.display()
        )));
    }
    Ok(())
}

/// Hold the profiles directory for one whole operation (see
/// `ProfileDirectoryLock`); taken before any assignment or library lock.
fn lock_profiles(root: &Path) -> Result<wayexpand_core::ProfileDirectoryLock> {
    wayexpand_core::ProfileDirectoryLock::acquire(root).map_err(|error| {
        config_error(format!(
            "another profile operation is in progress or the profiles directory is unusable: {}",
            error.safe_summary()
        ))
    })
}

fn prepare_profile_root(root: &Path) -> Result<()> {
    std::fs::create_dir_all(root)
        .map_err(|error| config_error(format!("could not create profiles directory: {error}")))?;
    let metadata = std::fs::symlink_metadata(root)
        .map_err(|error| config_error(format!("could not inspect profiles directory: {error}")))?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        bail!("profiles path must be a real directory owned by the current user");
    }
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))
        .map_err(|error| config_error(format!("could not secure profiles directory: {error}")))?;
    Ok(())
}

fn write_profile_active(path: &Path, name: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| config_error("profile state has no parent"))?;
    let temporary = parent.join(format!(
        ".active-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|error| config_error(format!("could not create profile state: {error}")))?;
    use std::io::Write;
    file.write_all(name.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| config_error(format!("could not write profile state: {error}")))?;
    std::fs::rename(&temporary, path)
        .map_err(|error| config_error(format!("could not activate profile state: {error}")))?;
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| config_error(format!("could not sync profiles directory: {error}")))?;
    Ok(())
}

/// Profile libraries are real files of this user directly in the secured
/// profiles directory (WX-1230E-09). A link (to another library, perhaps
/// outside it) or any other kind of file is refused, never read through or
/// written through: a checkpoint through a link would overwrite whatever it
/// points at. `Ok(false)` when there is no such file yet.
fn profile_member_exists(path: &Path) -> Result<bool> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(config_error(format!(
                "could not inspect profile {}: {error}",
                path.display()
            )))
        }
    };
    if metadata.file_type().is_symlink()
        || !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err(config_error(format!(
            "profile {} must be a regular file of this user, not a link or another kind of file; replace it with a copy of the library it should hold",
            path.display()
        )));
    }
    Ok(true)
}

/// Save the current library as `profile`'s checkpoint. Only a valid,
/// unreserved name is written, so the assignment file can never be
/// recreated as a library (WX-1229D-03).
fn checkpoint_profile(root: &Path, profile: &str, source: &str) -> Result<()> {
    validate_profile_name(profile)?;
    let target = root.join(format!("{profile}.toml"));
    profile_member_exists(&target)?;
    Config::save_atomic_text(target, source).map_err(|error| {
        config_error(format!(
            "could not checkpoint active profile: {}",
            error.safe_summary()
        ))
    })
}

/// What the `profiles/active` marker names.
#[derive(Debug, PartialEq, Eq)]
enum ActiveMarker {
    None,
    Profile(String),
    /// A name now reserved (an older release allowed `profile create
    /// applications`). Its library is still the primary one; the marker is
    /// repaired rather than obeyed, so no checkpoint recreates the reserved
    /// file (WX-1229D-03).
    Reserved(String),
}

/// The marker holds one profile name; anything longer is not a marker.
const MAX_ACTIVE_MARKER_BYTES: u64 = 64;

/// Read the marker through one descriptor: opened without following links
/// or blocking, checked as a private regular file of this user by that
/// descriptor, and read only up to a few bytes (WX-1229D-02).
fn read_active_marker(path: &Path) -> Result<ActiveMarker> {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ActiveMarker::None)
        }
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            bail!("active profile state must be a private user-owned regular file")
        }
        Err(error) => {
            return Err(config_error(format!(
                "could not open active profile state: {error}"
            )))
        }
    };
    let metadata = file.metadata().map_err(|error| {
        config_error(format!("could not inspect active profile state: {error}"))
    })?;
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        bail!("active profile state must be a private user-owned regular file");
    }
    if metadata.len() > MAX_ACTIVE_MARKER_BYTES {
        bail!("active profile state is too large to name a profile");
    }
    let mut bytes = Vec::new();
    file.take(MAX_ACTIVE_MARKER_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| config_error(format!("could not read active profile state: {error}")))?;
    if bytes.len() as u64 > MAX_ACTIVE_MARKER_BYTES {
        bail!("active profile state is too large to name a profile");
    }
    let name = String::from_utf8(bytes)
        .map_err(|_| config_error("active profile state is not valid UTF-8".to_owned()))?;
    if wayexpand_core::RESERVED_PROFILE_NAMES.contains(&name.as_str()) {
        return Ok(ActiveMarker::Reserved(name));
    }
    validate_profile_name(&name)?;
    Ok(ActiveMarker::Profile(name))
}

/// The active profile; a reserved name counts as none.
fn read_profile_active(path: &Path) -> Result<Option<String>> {
    Ok(match read_active_marker(path)? {
        ActiveMarker::Profile(name) => Some(name),
        ActiveMarker::None | ActiveMarker::Reserved(_) => None,
    })
}

/// Remove a marker that names a reserved profile. The caller holds the
/// profiles directory lock. The primary library, which that profile
/// served, is left as it is, so nothing is lost; the marker is removed only
/// if it still names the reserved profile.
fn repair_reserved_active_marker(path: &Path) -> Result<Option<String>> {
    let ActiveMarker::Reserved(name) = read_active_marker(path)? else {
        return Ok(None);
    };
    match std::fs::remove_file(path) {
        Ok(()) => Ok(Some(name)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(config_error(format!(
            "could not repair active profile state: {error}"
        ))),
    }
}

fn reserved_marker_note(name: &str) {
    println!("The active profile was `{name}`, a name now reserved; its snippets are the current library, which is unchanged. No profile is active now; `wayexpand profile create <new-name>` saves them as a profile.");
}

#[cfg(test)]
mod profile_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// WX-1229-02: an assignment on a route that cannot identify the
    /// focused application is reported, since matching then pauses.
    #[test]
    fn assigning_an_application_warns_when_the_daemon_cannot_identify_it() {
        let tracked = "source=input-method\nwindow_tracker_connected=true\n";
        assert_eq!(application_identity_warning(tracked), None);
        let untracked = "source=evdev\nwindow_tracker_connected=false\n";
        assert!(application_identity_warning(untracked)
            .unwrap()
            .contains("no window tracking"));
        // A status without the field is not taken as tracked.
        assert!(application_identity_warning("source=evdev\n").is_some());
        // A key that only starts with the field's name is not the field.
        assert!(application_identity_warning("window_tracker_connected_extra=true\n").is_some());
        // The IBus route's control-only companion reports `stdin`.
        let ibus = "source=stdin\nwindow_tracker_connected=false\n";
        assert!(application_identity_warning(ibus)
            .unwrap()
            .contains("wayexpand ibus status"));
    }

    fn temp_dir() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("wayexpand-profile-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    /// WX-1230-09: listing profiles changes nothing: no directory is
    /// created, no permission repaired, no file or timestamp touched.
    #[test]
    fn listing_profiles_never_changes_the_filesystem() {
        use std::os::unix::fs::MetadataExt;
        let list = |config: &Path| {
            profile_command_with(["list".to_owned(), config.display().to_string()].into_iter())
        };
        let snapshot = |dir: &Path| {
            let mut entries: Vec<_> = walk(dir)
                .into_iter()
                .map(|path| {
                    let metadata = std::fs::symlink_metadata(&path).unwrap();
                    (
                        path,
                        metadata.mode(),
                        metadata.uid(),
                        metadata.size(),
                        metadata.mtime_nsec() + metadata.mtime() * 1_000_000_000,
                        metadata.ctime_nsec() + metadata.ctime() * 1_000_000_000,
                    )
                })
                .collect();
            entries.sort();
            entries
        };
        fn walk(dir: &Path) -> Vec<PathBuf> {
            let mut paths = vec![dir.to_path_buf()];
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() && !path.is_symlink() {
                    paths.extend(walk(&path));
                } else {
                    paths.push(path);
                }
            }
            paths
        }
        let dir = temp_dir();
        let config = dir.join("expansions.toml");
        std::fs::write(&config, "").unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();

        // No profiles directory: listing does not create one.
        let before = snapshot(&dir);
        list(&config).unwrap();
        assert_eq!(snapshot(&dir), before);
        assert!(!dir.join("profiles").exists());

        // A private profiles directory with a profile, an active profile and
        // assignments: listed, and left exactly as it was.
        let root = dir.join("profiles");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        for (name, text) in [
            (
                "work.toml",
                "[[expansion]]\ntrigger = ';w'\nreplacement = 'work'\n",
            ),
            ("active", "work"),
            ("applications.toml", ""),
        ] {
            std::fs::write(root.join(name), text).unwrap();
            std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        let before = snapshot(&dir);
        list(&config).unwrap();
        assert_eq!(snapshot(&dir), before);

        // A directory others can use is refused with guidance, not repaired.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let before = snapshot(&dir);
        let error = list(&config).unwrap_err().to_string();
        assert!(error.contains("chmod 700"), "{error}");
        assert_eq!(snapshot(&dir), before);
        // A symlink in its place is refused too.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::rename(&root, dir.join("real")).unwrap();
        std::os::unix::fs::symlink(dir.join("real"), &root).unwrap();
        assert!(list(&config).is_err());

        // A directory that cannot be inspected (here, its parent is a file)
        // is reported, not listed as having no profiles (WX-1230B-09).
        let not_a_dir = dir.join("file");
        std::fs::write(&not_a_dir, "").unwrap();
        let error = list(&not_a_dir.join("expansions.toml"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("could not be inspected"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn profile_names_are_safe_path_components() {
        for name in ["personal", "customer-42", "work2"] {
            assert!(validate_profile_name(name).is_ok());
        }
        for name in ["", "../work", "Work", "-work", "work.name", "work/name"] {
            assert!(validate_profile_name(name).is_err(), "{name:?}");
        }
        // WX-1229C-02: the assignment map's file name is reserved.
        for name in wayexpand_core::RESERVED_PROFILE_NAMES {
            assert!(validate_profile_name(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn active_profile_state_is_private_and_round_trips() {
        let root = temp_dir();
        let path = root.join("active");
        assert_eq!(read_profile_active(&path).unwrap(), None);
        write_profile_active(&path, "personal").unwrap();
        assert_eq!(
            read_profile_active(&path).unwrap().as_deref(),
            Some("personal")
        );
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// `profile switch` wrote the selected profile over the library without
    /// a revision check, so an edit saved after the library was read and
    /// checkpointed was lost. Activation now refuses, and the edit stays.
    #[test]
    fn a_failed_rollback_is_reported_not_hidden() {
        let undone = profile_rollback_error(
            anyhow::anyhow!("marker write failed"),
            Ok(revision()),
            Ok(()),
            "work",
        );
        assert!(format!("{undone:#}").contains("was undone"), "{undone:#}");

        let edited = profile_rollback_error(
            anyhow::anyhow!("marker write failed"),
            Err(wayexpand_core::ConfigError::RevisionConflict),
            Ok(()),
            "work",
        );
        let message = format!("{edited:#}");
        assert!(message.contains("could not be fully undone"), "{message}");
        assert!(message.contains("left as edited"), "{message}");
        assert!(message.contains("marker write failed"), "{message}");

        let both = profile_rollback_error(
            anyhow::anyhow!("marker write failed"),
            Err(wayexpand_core::ConfigError::RevisionConflict),
            Err(anyhow::anyhow!("read-only")),
            "work",
        );
        assert!(format!("{both:#}").contains("marker could not be restored"));
    }

    fn revision() -> wayexpand_core::ConfigRevision {
        let root = temp_dir();
        let library = root.join("expansions.toml");
        std::fs::write(&library, "").unwrap();
        std::fs::set_permissions(&library, std::fs::Permissions::from_mode(0o600)).unwrap();
        let revision = Config::load_versioned(&library).unwrap().revision;
        std::fs::remove_dir_all(root).unwrap();
        revision
    }

    #[test]
    fn activating_a_profile_keeps_an_edit_saved_after_the_library_was_read() {
        let root = temp_dir();
        let library = root.join("expansions.toml");
        let text = |replacement: &str| {
            format!("[[expansion]]\ntrigger = \":x\"\nreplacement = \"{replacement}\"\n")
        };
        std::fs::write(&library, text("before")).unwrap();
        std::fs::set_permissions(&library, std::fs::Permissions::from_mode(0o600)).unwrap();
        let current = Config::load_versioned(&library).unwrap();

        let edited = library.with_extension("edit");
        std::fs::write(&edited, text("edited")).unwrap();
        std::fs::set_permissions(&edited, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(&edited, &library).unwrap();

        let error = activate_profile_text(&library, &text("profile"), &current.revision)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("changed while the profile was being switched"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&library).unwrap(), text("edited"));

        // Unchanged since it was read: the profile is activated.
        let current = Config::load_versioned(&library).unwrap();
        activate_profile_text(&library, &text("profile"), &current.revision).unwrap();
        assert_eq!(std::fs::read_to_string(&library).unwrap(), text("profile"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn active_profile_state_refuses_symlinks() {
        use std::os::unix::fs::symlink;
        let root = temp_dir();
        let target = root.join("target");
        let active = root.join("active");
        std::fs::write(&target, "personal").unwrap();
        symlink(&target, &active).unwrap();
        assert!(read_profile_active(&active).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// WX-1229D-02/03: the marker is read through one non-blocking
    /// descriptor with a small bound; a reserved name is reported, not
    /// obeyed.
    #[test]
    fn active_marker_reads_are_bounded_and_never_block() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir();
        let active = root.join("active");
        let private = |bytes: &[u8]| {
            let _ = std::fs::remove_file(&active);
            std::fs::write(&active, bytes).unwrap();
            std::fs::set_permissions(&active, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        private(b"applications");
        assert_eq!(
            read_active_marker(&active).unwrap(),
            ActiveMarker::Reserved("applications".into())
        );
        assert_eq!(read_profile_active(&active).unwrap(), None);
        assert_eq!(
            repair_reserved_active_marker(&active).unwrap().as_deref(),
            Some("applications")
        );
        assert!(!active.exists());

        private(&[b'a'; 65]);
        assert!(read_active_marker(&active).is_err());
        private(b"\xffwork");
        assert!(read_active_marker(&active).is_err());
        private(b"work");
        assert_eq!(repair_reserved_active_marker(&active).unwrap(), None);
        assert_eq!(
            read_profile_active(&active).unwrap().as_deref(),
            Some("work")
        );

        std::fs::remove_file(&active).unwrap();
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &active,
            rustix::fs::Mode::from_raw_mode(0o600),
        )
        .unwrap();
        assert!(
            read_active_marker(&active).is_err(),
            "a FIFO is refused without blocking"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// WX-1230E-09: a profile replaced by a link is never read or written
    /// through: switching away cannot overwrite the library it points at,
    /// switching to it or assigning it is refused, and nothing changes.
    #[test]
    fn linked_profiles_are_refused_without_touching_their_target() {
        let run = |config: &Path, words: &[&str]| {
            profile_command_with(
                words
                    .iter()
                    .map(|word| (*word).to_owned())
                    .chain([config.display().to_string()]),
            )
        };
        let write = |path: &Path, text: &str| {
            std::fs::write(path, text).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        let dir = temp_dir();
        let config = dir.join("expansions.toml");
        write(
            &config,
            "[[expansion]]\ntrigger = ';home'\nreplacement = 'x'\n",
        );
        run(&config, &["create", "home"]).unwrap();
        let root = dir.join("profiles");
        write(
            &root.join("work.toml"),
            "[[expansion]]\ntrigger = ';work'\nreplacement = 'x'\n",
        );
        let victim = dir.join("other-library.toml");
        let victim_text = "[[expansion]]\ntrigger = ';victim'\nreplacement = 'x'\n";
        write(&victim, victim_text);

        // The active profile's file now links to another library.
        std::fs::remove_file(root.join("home.toml")).unwrap();
        std::os::unix::fs::symlink(&victim, root.join("home.toml")).unwrap();
        let primary = std::fs::read(&config).unwrap();
        let error = run(&config, &["switch", "work"]).unwrap_err().to_string();
        assert!(error.contains("regular file"), "{error}");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), victim_text);
        assert_eq!(std::fs::read(&config).unwrap(), primary);
        assert_eq!(
            std::fs::read_to_string(root.join("active")).unwrap(),
            "home"
        );

        // Switching to, or assigning, a linked profile is refused too.
        std::os::unix::fs::symlink(&victim, root.join("linked.toml")).unwrap();
        assert!(run(&config, &["switch", "linked"]).is_err());
        assert!(run(&config, &["assign-app", "org.example.App", "linked"]).is_err());
        assert_eq!(std::fs::read(&config).unwrap(), primary);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), victim_text);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
