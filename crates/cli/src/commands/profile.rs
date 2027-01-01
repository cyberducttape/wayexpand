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
    const USAGE: &str = "usage: wayexpand profile list [--json] [config]\n       wayexpand profile create <name> [config]\n       wayexpand profile switch <name> [config]\n       wayexpand profile remove <name> [config]\n       wayexpand profile recover <name>|--no-active [--discard-unreadable-record] [config]\n       wayexpand profile claim [--no-active] [config]\n       wayexpand profile assign-app <app-id> <profile> [config]\n       wayexpand profile unassign-app <app-id> [config]\n       wayexpand profile reset-assignments [--yes] [config]";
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
    if action == "claim" {
        let mut no_active = false;
        let mut config_path = None;
        for argument in args.by_ref() {
            match argument.as_str() {
                "--no-active" => no_active = true,
                _ if config_path.is_none() => {
                    config_path = Some(crate::args::config_path_arg(argument)?)
                }
                _ => usage_bail!("{USAGE}"),
            }
        }
        return claim_profiles(&config_path.unwrap_or_else(default_config_path), no_active);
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
    let mut discard_unreadable_record = false;
    let mut json = false;
    let mut rest: Vec<String> = args.collect();
    if action == "list" {
        rest.retain(|argument| {
            let flag = argument == "--json";
            json |= flag;
            !flag
        });
    }
    if action == "recover" {
        rest.retain(|argument| {
            let flag = argument == "--discard-unreadable-record";
            discard_unreadable_record |= flag;
            !flag
        });
    }
    if rest.len() > 1 {
        usage_bail!("{USAGE}");
    }
    let config_path = rest
        .pop()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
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
    let mut list = ProfileList::new();
    // WX-1231G-03: everything `list` reports is judged against one state of
    // its sources, or the listing says it is not. Taken before any of them
    // is read, so a change landing between two reads is caught.
    let sources_before =
        (action == "list" && root_present).then(|| ListSources::read(&config_path, &root));
    // WX-1231G-01: only the library that owns the directory changes it;
    // `list` only reports another owner.
    let foreign_owner = if action == "list" {
        if root_present {
            owner_problem(&config_path)
        } else {
            None
        }
    } else {
        // Recovery rewrites a marker it cannot read.
        ensure_profile_owner(&active_path, &config_path, action == "recover")?;
        None
    };
    if action == "recover" {
        return recover_switch_command(
            &root,
            &active_path,
            &config_path,
            name.as_deref().unwrap(),
            discard_unreadable_record,
        );
    }
    if action != "list" {
        // WX-1230E-03: settle an interrupted switch before anything reads
        // the marker or checkpoints the library over a profile.
        if let Some(note) = settle_interrupted_switch(&root, &active_path, &config_path)? {
            eprintln!("{note}");
        }
        if let Some(name) = repair_reserved_active_marker(&active_path)? {
            reserved_marker_note(&name);
        }
    } else if root_present {
        match read_switch_journal(&root) {
            Ok(Some(journal)) => {
                list.interrupted_switch = true;
                let settles = settle_plan(&root, &active_path, &config_path, &journal).is_ok();
                list.changes = if settles {
                    "settles_first"
                } else {
                    "recover_required"
                };
                list.note(journal.interrupted_note(&config_path, settles));
            }
            Ok(None) => {}
            Err(error) => {
                list.interrupted_switch = true;
                list.changes = "recover_required";
                list.note(format!("note: {error:#}"));
            }
        }
    }
    if let Some(problem) = &foreign_owner {
        list.owned = false;
        list.changes = "not_owner";
        list.note(format!("note: {problem}"));
    }
    // Another library's active profile is not this library's.
    let active = if foreign_owner.is_some() {
        None
    } else {
        read_profile_active(&active_path)?
    };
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
                if json {
                    list.print_json(&config_path, None, &[]);
                } else {
                    println!(
                        "No profiles yet. Create one with `wayexpand profile create personal`."
                    );
                }
                return Ok(());
            }
            // WX-1230E-08: "valid" means a switch would accept it, judged
            // as `switch` judges it: with the installation settings carried
            // from the primary library and the snippet layers the daemon
            // and the IBus engine merge on top. Read-only.
            // Never `.ok()`: an unreadable primary makes every profile
            // `unknown`, not `valid` (WX-1230F-06).
            let mut layers = LayerContext::new(&config_path);
            let current = Config::load_read_only(&config_path);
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
                    // The active profile's file is only a checkpoint; its
                    // live copy is the primary library, judged instead.
                    let state = if active.as_deref() == Some(profile) {
                        active_state(&config_path, &path, &current, &mut layers)
                    } else {
                        list_state(&config_path, &current, &path, &mut layers)
                    };
                    list.rows.push((profile.to_owned(), state));
                    #[cfg(debug_assertions)]
                    if let Some(edited) = std::env::var_os("WAYEXPAND_TEST_PROFILE_LIST_EDIT")
                        .filter(|_| list.rows.len() == 1)
                    {
                        // Integration tests: the named file changes (or
                        // appears) while the profiles are judged. Debug
                        // builds only.
                        use std::io::Write;
                        std::fs::OpenOptions::new()
                            .append(true)
                            .create(true)
                            .open(&edited)
                            .and_then(|mut file| file.write_all(b"\n# edited while listing\n"))
                            .map_err(|error| config_error(format!("test edit: {error}")))?;
                    }
                }
            }
            list.notes_before_rows = list.notes.len();
            // `valid` above means a switch would accept the profile, which
            // lets through a failure the current library already has. Such
            // a failure (from the primary, a clashing or broken layer, or a
            // layer that changed while read) is said once here, computed
            // directly, with the profiles whose switch would load.
            if layers.layered && layers.current.is_none() {
                if let (Ok(current), Ok(policy)) = (&current, layers.policy()) {
                    layers.current = Some(wayexpand_core::EffectiveLibrary::with_primary(
                        &config_path,
                        &policy,
                        current.config.clone(),
                        current.source(),
                    ));
                }
            }
            // Nothing is printed before this: a listing judged across a
            // change reports no state and recommends no profile.
            if sources_before != Some(ListSources::read(&config_path, &root)) {
                for (_, state) in &mut list.rows {
                    *state = "unknown: the profiles, the library or the snippet layers changed while they were read; list again".to_owned();
                }
                list.changes = "unknown";
                list.note(
                    "note: the profiles, the library or the snippet layers changed while they were read, so nothing above is certain; run `wayexpand profile list` again"
                        .to_owned(),
                );
            } else if let Some(Err(wayexpand_core::EffectiveLibraryError::Unstable)) =
                &layers.current
            {
                // Transient: nothing to switch away from.
                list.note(
                    "note: the snippet layers changed while they were read; run `wayexpand profile list` again"
                        .to_owned(),
                );
            } else if let Some(Err(error)) = &layers.current {
                let remedy = if layers.would_load.is_empty() {
                    "no profile listed as valid would load with them either".to_owned()
                } else {
                    layers.would_load.sort();
                    format!(
                        "of the profiles listed as valid, a switch to {} would load{}",
                        layers.would_load.join(", "),
                        if active.is_none() {
                            // With no profile active a switch first saves
                            // the library as a profile of its own
                            // (WX-1231G-02).
                            " (no profile is active, so a switch first saves the current library as a profile `unsaved-<time>`)".to_owned()
                        } else {
                            String::new()
                        }
                    )
                };
                list.note(format!(
                    "note: the served library does not load with the other snippet layers ({}); {remedy}",
                    error.safe_summary()
                ));
            }
            let assigned: Vec<_> = assignments.applications.iter().collect();
            if json {
                list.print_json(&config_path, active.as_deref(), &assigned);
            } else {
                list.print_text(active.as_deref(), &assigned);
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
            #[cfg(test)]
            BEFORE_CREATE.with(|hook| {
                if let Some(hook) = hook.borrow_mut().take() {
                    hook();
                }
            });
            // WX-1231G-05: created, never replacing: a file or link that
            // appeared at the name since the check above is left alone.
            create_private_file(
                &target,
                current.source().as_bytes(),
                &format!("profile {name}"),
            )?;
            write_profile_active(&active_path, &config_path, Some(name))?;
            if let Err(error) = record_checkpoint_base(&root, name, current.source().as_bytes()) {
                eprintln!("warning: profile {name} is active, but what its saved copy holds could not be recorded, so an outside edit to it will not be recognised: {error:#}");
            }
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
                return Err(config_error(format!("profile {name} does not exist")));
            }
            let current = Config::load_versioned(&config_path)
                .map_err(|error| config_load_error(&config_path, error))?;
            // WX-1231G-02: what the profile's own file holds, read before it
            // is judged: `selected` carries the primary's installation
            // settings and is not the file's bytes. An edit landing after
            // this read is then kept by the next checkpoint, never missed.
            let saved_copy = read_regular_snapshot(&target, "profile", libc::O_NOFOLLOW)?;
            let selected = match switch_candidate(
                &config_path,
                &current,
                &target,
                &mut LayerContext::new(&config_path),
            ) {
                Ok(selected) => selected,
                Err(SwitchRefusal::Missing) => {
                    return Err(config_error(format!("profile {name} does not exist")))
                }
                Err(
                    SwitchRefusal::Invalid(error)
                    | SwitchRefusal::LayerConflict(error)
                    | SwitchRefusal::Unassessable(error),
                ) => return Err(error),
            };
            if let Some(active_profile) = active.as_deref() {
                checkpoint_profile(&root, active_profile, current.source())?;
            } else if let Some(saved) = preserve_unsaved_library(&root, current.source())? {
                // WX-1231G-02: with no active profile the library is no
                // profile's copy; it is kept as a profile of its own before
                // being replaced, never silently dropped.
                eprintln!(
                    "note: the library had no active profile, so it was saved as profile {saved}; `wayexpand profile switch {saved}` brings it back"
                );
            }
            fault_point("after-checkpoint")?;
            // WX-1230E-03: the primary library and the marker are two
            // files. Record the intent durably first, so an interruption
            // between them is finished or undone by the next profile
            // change instead of checkpointing one profile's library over
            // another's.
            write_switch_journal(
                &root,
                &SwitchJournal {
                    primary: journal_primary(&config_path)?,
                    from: active.clone(),
                    to: name.to_owned(),
                    before: library_digest(current.source().as_bytes()),
                    after: library_digest(selected.source().as_bytes()),
                },
            )?;
            fault_point("after-journal")?;
            #[cfg(test)]
            BEFORE_ACTIVATION.with(|hook| {
                if let Some(hook) = hook.borrow_mut().take() {
                    hook();
                }
            });
            let activated = match fault_point("activation-refused")
                .and_then(|()| {
                    activate_profile_text(&config_path, selected.source(), &current.revision)
                })
                // A commit reported as failed after the bytes landed
                // (durability uncertain, rollback failed).
                .and_then(|activated| fault_point("activation-uncertain").map(|()| activated))
            {
                Ok(activated) => activated,
                Err(error) => {
                    // WX-1230F-02: an error does not prove that nothing
                    // was replaced (a commit whose durability is
                    // uncertain, a failed rollback). The record goes
                    // only when nothing was activated (a plain revision
                    // conflict: another save won) or the library is
                    // verifiably the old one.
                    if error.downcast_ref::<NothingActivated>().is_some()
                        || primary_digest(&config_path).as_deref()
                            == Some(library_digest(current.source().as_bytes()).as_str())
                    {
                        let _ = remove_switch_journal(&root);
                        // Keep the configuration exit code: NothingActivated
                        // is only a marker, not a CliError.
                        if error.downcast_ref::<NothingActivated>().is_some() {
                            return Err(config_error(error.to_string()));
                        }
                        return Err(error);
                    }
                    return Err(error.context(format!(
                            "the library may already hold profile {name}; the switch record is kept, so the next profile change finishes or undoes it from the library's content (or run `wayexpand profile recover`)"
                        )));
                }
            };
            fault_point("after-primary")?;
            if let Err(error) = write_profile_active(&active_path, &config_path, Some(name)) {
                // Put the library back only if nothing replaced the profile
                // just written, and say so when it could not be put back.
                let restored = Config::save_atomic_text_if_revision_matches(
                    &config_path,
                    current.source(),
                    &activated,
                );
                let marker = write_profile_active(&active_path, &config_path, active.as_deref());
                // Only a verified old library and old marker end the record.
                if restored.is_ok()
                    && marker.is_ok()
                    && primary_digest(&config_path).as_deref()
                        == Some(library_digest(current.source().as_bytes()).as_str())
                {
                    let _ = remove_switch_journal(&root);
                }
                return Err(profile_rollback_error(error, restored, marker, name));
            }
            fault_point("after-marker")?;
            if let Err(error) = record_checkpoint_base(&root, name, &saved_copy) {
                eprintln!("warning: profile {name} is active, but what its saved copy holds could not be recorded, so an outside edit to it will not be recognised: {error:#}");
            }
            if let Err(error) = remove_switch_journal(&root) {
                // The switch itself is complete; the record is settled (as
                // finished) by the next profile change.
                eprintln!("warning: profile {name} is active, but its switch record could not be removed: {error:#}");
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
    ensure_profile_owner(&root.join("active"), config_path, false)?;
    let assignments_path = root.join("applications.toml");
    let normalized_app = wayexpand_core::ProfileAssignments::normalize_application_id(app_id)
        .map_err(|error| config_error(error.to_string()))?;
    if let Some(name) = profile {
        validate_profile_name(name)?;
        let profile_path = root.join(format!("{name}.toml"));
        if !profile_member_exists(&profile_path)? {
            return Err(config_error(format!("profile {name} does not exist")));
        }
        // Judged as the daemon serves it: with the primary's installation
        // settings and the snippet layers (WX-1230F-06).
        let current = Config::load_read_only(config_path)
            .map_err(|error| config_load_error(config_path, error))?;
        let mut layers = LayerContext::new(config_path);
        match switch_candidate(config_path, &current, &profile_path, &mut layers) {
            // WX-1231G-03: a switch accepts a profile that fails no worse
            // than the current library (so a broken shared layer can still
            // be left), but an assigned application is served the profile
            // itself and pauses when it does not load: it must load.
            Ok(selected) if layers.layered => {
                let policy = layers.policy().map_err(|refusal| match refusal {
                    SwitchRefusal::Invalid(error)
                    | SwitchRefusal::LayerConflict(error)
                    | SwitchRefusal::Unassessable(error) => error,
                    SwitchRefusal::Missing => config_error("organization policy is missing"),
                })?;
                if let Err(error) = wayexpand_core::EffectiveLibrary::with_primary(
                    config_path,
                    &policy,
                    selected.config.clone(),
                    selected.source(),
                ) {
                    bail!(
                        "profile {name} does not load with the other snippet layers ({}), so the application would pause; fix the layers or the profile first. Nothing was changed",
                        error.safe_summary()
                    );
                }
            }
            Ok(_) => {}
            Err(SwitchRefusal::Missing) => {
                return Err(config_error(format!("profile {name} does not exist")))
            }
            Err(
                SwitchRefusal::Invalid(error)
                | SwitchRefusal::LayerConflict(error)
                | SwitchRefusal::Unassessable(error),
            ) => return Err(error),
        }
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
    // Another library's assignments are not this library's to move aside
    // (WX-1231G-01).
    if path.parent().is_some_and(Path::exists) {
        if let Some(problem) = owner_problem(config_path) {
            bail!("{problem}. Nothing was changed");
        }
    }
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

/// An activation refused before anything of it became live (WX-1230F-02):
/// the one error after which the switch record may go without checking.
#[derive(Debug)]
struct NothingActivated;

impl std::fmt::Display for NothingActivated {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "the library changed while the profile was being switched; nothing was activated, run the switch again",
        )
    }
}

impl std::error::Error for NothingActivated {}

fn activate_profile_text(
    config_path: &Path,
    text: &str,
    expected: &wayexpand_core::ConfigRevision,
) -> Result<wayexpand_core::ConfigRevision> {
    Config::save_atomic_text_if_revision_matches(config_path, text, expected).map_err(|error| {
        match error {
            // Core returns a plain conflict only when ours is not live: a
            // newer save won and nothing of this switch was written.
            wayexpand_core::ConfigError::RevisionConflict => anyhow::Error::new(NothingActivated),
            error => config_error(format!(
                "could not activate profile: {}",
                error.safe_summary()
            )),
        }
    })
}

/// Why a profile cannot be switched to, kept typed so `list` can tell a
/// profile that is wrong from one it could not judge (WX-1230F-06).
enum SwitchRefusal {
    /// No such profile file.
    Missing,
    /// The profile file, or the library it holds, is unusable.
    Invalid(anyhow::Error),
    /// It defines a trigger the snippet layers served on top also define.
    LayerConflict(anyhow::Error),
    /// What it would be judged against (the organization policy) could not
    /// be read: neither valid nor invalid.
    Unassessable(anyhow::Error),
}

/// The organization policy and the current library's effective library,
/// computed once per `list` rather than once per profile.
struct LayerContext {
    /// Profiles a switch would accept whose library would load with the
    /// layers, recorded only while the current library does not.
    would_load: Vec<String>,
    layered: bool,
    policy: Option<Result<wayexpand_core::OrganizationPolicy, String>>,
    current:
        Option<Result<wayexpand_core::EffectiveLibrary, wayexpand_core::EffectiveLibraryError>>,
}

impl LayerContext {
    fn new(config_path: &Path) -> Self {
        Self {
            would_load: Vec::new(),
            layered: wayexpand_core::serves_standard_layers(config_path),
            policy: None,
            current: None,
        }
    }

    /// The organization policy, read once.
    fn policy(&mut self) -> std::result::Result<wayexpand_core::OrganizationPolicy, SwitchRefusal> {
        match self.policy.get_or_insert_with(|| {
            crate::doctor::policy::load_policy().map_err(|error| error.to_string())
        }) {
            Ok(policy) => Ok(policy.clone()),
            Err(error) => Err(SwitchRefusal::Unassessable(config_error(format!(
                "the organization policy could not be read: {error}"
            )))),
        }
    }
}

/// The state of everything `list` reads, to tell whether it changed in
/// between. A source that cannot be read is part of the state, with its
/// reason, so it never hides a change to another one.
#[derive(PartialEq)]
struct ListSources {
    /// The primary library, by content.
    primary: std::result::Result<String, String>,
    /// The organization policy and the standard layers, when served; the
    /// policy is read again each time, never taken from `LayerContext`.
    layers: Option<std::result::Result<u64, String>>,
    /// The `snippets.d` beside the library, read for any library.
    adjacent: u64,
    /// The profiles directory: its files, the active marker, the switch
    /// record and the application assignments.
    profiles: std::result::Result<u64, String>,
}

impl ListSources {
    fn read(config_path: &Path, root: &Path) -> Self {
        let profiles = std::fs::read_dir(root)
            .and_then(|entries| {
                entries
                    .map(|entry| entry.map(|entry| entry.path()))
                    .collect::<std::io::Result<Vec<_>>>()
            })
            .map(|mut paths| {
                paths.push(root.to_owned());
                wayexpand_core::FleetConfig::source_metadata_signature(paths)
            })
            .map_err(|error| error.to_string());
        Self {
            primary: read_primary_snapshot(config_path)
                .map(|bytes| library_digest(&bytes))
                .map_err(|error| format!("{error:#}")),
            layers: wayexpand_core::serves_standard_layers(config_path).then(|| {
                crate::doctor::policy::load_policy()
                    .map(|policy| {
                        wayexpand_core::FleetConfig::standard_source_signature_for_policy(&policy)
                    })
                    .map_err(|error| error.to_string())
            }),
            adjacent: wayexpand_core::FleetConfig::adjacent_source_signature(
                config_path.parent().unwrap_or_else(|| Path::new(".")),
            ),
            profiles,
        }
    }
}

/// The library a switch to the profile at `target` would write, judged
/// exactly as `switch` judges it, in this order: the member rule (a regular
/// file of this user), the library itself, the installation settings
/// carried from the primary, the library's own validation, then the
/// snippet layers the daemon and the IBus engine merge on top. Shared by
/// `switch` and `list` (WX-1230E-08, WX-1230F-06). Read-only.
fn switch_candidate(
    config_path: &Path,
    current: &wayexpand_core::LoadedConfig,
    target: &Path,
    layers: &mut LayerContext,
) -> std::result::Result<wayexpand_core::LoadedConfig, SwitchRefusal> {
    match profile_member_exists(target) {
        Ok(true) => {}
        Ok(false) => return Err(SwitchRefusal::Missing),
        Err(error) => return Err(SwitchRefusal::Invalid(error)),
    }
    // The member rule for the file read: its identity is taken before and
    // after the load, as the daemon's loader does, so a link or another
    // file in place at either check is refused. (A link swapped in and back
    // between the two by the same user is not caught.)
    let identity = || {
        wayexpand_core::profile_member_identity(target).map_err(|error| {
            SwitchRefusal::Invalid(config_error(format!(
                "profile is not a regular file of this user: {}",
                error.safe_summary()
            )))
        })
    };
    let before = identity()?;
    let selected = Config::load_read_only(target)
        .map_err(|error| SwitchRefusal::Invalid(config_load_error(target, error)))?;
    if identity()? != before {
        return Err(SwitchRefusal::Invalid(config_error(
            "profile was replaced while it was read; try again",
        )));
    }
    let invalid = |summary: String| {
        SwitchRefusal::Invalid(config_error(format!(
            "profile library is invalid: {summary}"
        )))
    };
    // WX-1229C-05: the installation settings `wayexpand setup` chose stay;
    // the profile brings its snippets and library settings.
    let selected = wayexpand_core::InstallationSettings::carry_into(&selected, current)
        .map_err(|error| invalid(error.safe_summary()))?;
    wayexpand_core::FleetConfig::validate_library(
        selected.config.clone(),
        config_path.parent().unwrap_or_else(|| Path::new(".")),
    )
    .map_err(|error| invalid(error.safe_summary()))?;
    if !layers.layered {
        return Ok(selected);
    }
    // The daemon merges the same snippet layers (installed packs,
    // organization snippets, `snippets.d`) on top of a profile as on top of
    // the default library, and a trigger defined in two of them stops it
    // loading; `validate_library` checks only `snippets.d`. A failure the
    // current library already has in exactly the same way (an unrelated
    // broken layer) does not block the profile.
    let policy = layers.policy()?;
    let library = |loaded: &wayexpand_core::LoadedConfig| {
        wayexpand_core::EffectiveLibrary::with_primary(
            config_path,
            &policy,
            loaded.config.clone(),
            loaded.source(),
        )
    };
    let current_library = layers.current.get_or_insert_with(|| library(current));
    if matches!(
        current_library,
        Err(wayexpand_core::EffectiveLibraryError::Unstable)
    ) {
        return Err(SwitchRefusal::Unassessable(config_error(
            "the snippet layers changed while they were read; try again",
        )));
    }
    match wayexpand_core::candidate_regresses(current_library, library(&selected)) {
        None => Ok(selected),
        // The layers changed while they were read: nothing to judge yet.
        Some(wayexpand_core::EffectiveLibraryError::Unstable) => Err(SwitchRefusal::Unassessable(
            config_error("the snippet layers changed while they were read; try again"),
        )),
        Some(error) => Err(SwitchRefusal::LayerConflict(config_error(format!(
            "the profile would not load with the other snippet layers: {}",
            error.safe_summary()
        )))),
    }
}

/// How `list` labels a profile: `valid` only when a switch would accept
/// it; `unknown` when that cannot be judged (WX-1230F-06).
/// The active profile in `list`: its live copy is the primary library, so
/// that is judged, by the same steps a switch applies to a candidate except
/// the carried settings (it is their source).
fn active_state(
    config_path: &Path,
    profile_file: &Path,
    current: &std::result::Result<wayexpand_core::LoadedConfig, wayexpand_core::ConfigError>,
    layers: &mut LayerContext,
) -> String {
    if profile_member_exists(profile_file).is_err() {
        return "invalid: not a regular file of this user".into();
    }
    let current = match current {
        Ok(current) => current,
        Err(error) => {
            return format!(
                "unknown: the primary library could not be read ({})",
                error.safe_summary()
            )
        }
    };
    if wayexpand_core::FleetConfig::validate_library(
        current.config.clone(),
        config_path.parent().unwrap_or_else(|| Path::new(".")),
    )
    .is_err()
    {
        return "invalid".into();
    }
    if !layers.layered {
        return "valid".into();
    }
    let policy = match layers.policy() {
        Ok(policy) => policy,
        Err(_) => return "unknown: the organization policy could not be read".into(),
    };
    let current_library = layers.current.get_or_insert_with(|| {
        wayexpand_core::EffectiveLibrary::with_primary(
            config_path,
            &policy,
            current.config.clone(),
            current.source(),
        )
    });
    // A switch to the active profile would write the same library, so the
    // layer check (a failure the current library already has passes) holds
    // by definition. Whether that library loads is reported once, for every
    // profile alike, after the list.
    let _ = current_library;
    "valid".into()
}

fn list_state(
    config_path: &Path,
    current: &std::result::Result<wayexpand_core::LoadedConfig, wayexpand_core::ConfigError>,
    target: &Path,
    layers: &mut LayerContext,
) -> String {
    // The member rule first: a link or other file is invalid even when the
    // primary cannot be read.
    if profile_member_exists(target).is_err() {
        return "invalid: not a regular file of this user".into();
    }
    let current = match current {
        Ok(current) => current,
        Err(error) => {
            return format!(
                "unknown: the primary library could not be read ({})",
                error.safe_summary()
            )
        }
    };
    match switch_candidate(config_path, current, target, layers) {
        Ok(selected) => {
            // A switch lets through a failure the current library already
            // has; whether this one would load is kept for the note.
            if matches!(layers.current, Some(Err(_))) {
                let loads = layers.policy().is_ok_and(|policy| {
                    wayexpand_core::EffectiveLibrary::with_primary(
                        config_path,
                        &policy,
                        selected.config.clone(),
                        selected.source(),
                    )
                    .is_ok()
                });
                if loads {
                    if let Some(name) = target.file_stem().and_then(|name| name.to_str()) {
                        layers.would_load.push(name.to_owned());
                    }
                }
            }
            "valid".into()
        }
        Err(SwitchRefusal::Missing | SwitchRefusal::Invalid(_)) => "invalid".into(),
        Err(SwitchRefusal::LayerConflict(_)) => {
            "invalid: conflicts with the other snippet layers".into()
        }
        Err(SwitchRefusal::Unassessable(error)) => format!("unknown: {error}"),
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

/// Write the marker bound to `config_path`'s library by its file name
/// (WX-1231G-01); no active profile keeps the owner.
fn write_profile_active(path: &Path, config_path: &Path, name: Option<&str>) -> Result<()> {
    let owner = wayexpand_core::profile_owner_name(config_path).ok_or_else(|| {
        config_error("the library's file name cannot be recorded in the profile state".to_owned())
    })?;
    let marker = wayexpand_core::ProfileMarker {
        owner: Some(owner),
        profile: name.map(str::to_owned),
    };
    let text = marker.encode().ok_or_else(|| {
        config_error("the library path cannot be recorded in the profile state".to_owned())
    })?;
    write_private_file(path, text.as_bytes(), "profile state")
}

/// The record of a profile switch in progress (WX-1230E-03), written
/// before the primary library is replaced and removed once the marker
/// names the new profile.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SwitchJournal {
    /// The primary library the switch replaced (canonical path): profiles
    /// of several libraries in one directory share this record, so it is
    /// settled only against its own library (WX-1230F-04).
    primary: String,
    from: Option<String>,
    to: String,
    /// SHA-256 of the primary library before and after the switch.
    before: String,
    after: String,
}

const SWITCH_JOURNAL_FILE: &str = "switch-journal";
const SWITCH_JOURNAL_HEADER: &str = "wayexpand-profile-switch 2";
const MAX_SWITCH_JOURNAL_BYTES: u64 = 8192;

impl SwitchJournal {
    fn encode(&self) -> String {
        format!(
            "{SWITCH_JOURNAL_HEADER}\nprimary={}\nfrom={}\nto={}\nbefore={}\nafter={}\n",
            self.primary,
            self.from.as_deref().unwrap_or(""),
            self.to,
            self.before,
            self.after
        )
    }

    fn decode(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != SWITCH_JOURNAL_HEADER {
            return None;
        }
        let mut field = |key: &str| {
            lines
                .next()?
                .strip_prefix(key)?
                .strip_prefix('=')
                .map(str::to_owned)
        };
        let primary = field("primary")?;
        let from = field("from")?;
        let to = field("to")?;
        let before = field("before")?;
        let after = field("after")?;
        let name_ok = |name: &str| wayexpand_core::profile_name_problem(name).is_none();
        let digest_ok = |digest: &str| {
            digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        };
        (primary.starts_with('/')
            && !primary.contains('\r')
            && (from.is_empty() || name_ok(&from))
            && name_ok(&to)
            && digest_ok(&before)
            && digest_ok(&after))
        .then(|| Self {
            primary,
            from: (!from.is_empty()).then_some(from),
            to,
            before,
            after,
        })
        // Exactly what `encode` writes (WX-1231G-04): `lines()` would also
        // take CR line ends, a missing final newline or trailing lines.
        .filter(|journal| journal.encode() == text)
    }

    fn origin_label(&self) -> String {
        self.from
            .as_deref()
            .map_or_else(|| "no profile".to_owned(), |name| format!("profile {name}"))
    }

    /// The advice `list` gives; the recovery command names the library
    /// `list` ran with unless it is the default one (WX-1231G-06).
    fn interrupted_note(&self, config_path: &Path, settles: bool) -> String {
        let library = if std::fs::canonicalize(config_path)
            .ok()
            .zip(std::fs::canonicalize(default_config_path()).ok())
            .is_some_and(|(selected, default)| selected == default)
        {
            String::new()
        } else {
            format!(" {}", shell_quote(&config_path.display().to_string()))
        };
        let next = if settles {
            "the next profile change for that library finishes or undoes it, or run"
        } else {
            "which profile the library belongs to cannot be told (it was edited since, or the profile is gone), so every profile change refuses until you run"
        };
        format!(
            "note: a switch of {} from {} to profile {} was interrupted; {next} `wayexpand profile recover <name>{library}` (or `--no-active` in place of <name>) naming the profile the current library belongs to",
            self.primary,
            self.origin_label(),
            self.to
        )
    }
}

/// Quote `text` for a POSIX shell when it needs it.
fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+,:@%".contains(c))
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// What `profile list` found, printed as text as it goes or, with
/// `--json`, as one schema-versioned object at the end (WX-1231G-06):
/// `{"schema": 1, "config", "owned", "interrupted_switch", "changes", "active",
/// "profiles": [{"name", "active", "state", "detail"}], "assignments":
/// [{"app_id", "profile"}], "notes"}`.
struct ProfileList {
    owned: bool,
    interrupted_switch: bool,
    /// Whether a profile change would go ahead now (WX-1231G-03), apart
    /// from each profile's own `state`: `ready`; `settles_first` (a
    /// pending switch record the change finishes or undoes on its own);
    /// `recover_required` (the record needs `profile recover`, so every
    /// change refuses); `not_owner` (another library's directory);
    /// `unknown` (something changed while it was read).
    changes: &'static str,
    rows: Vec<(String, String)>,
    /// `note: ...` lines, printed once the whole listing is settled.
    notes: Vec<String>,
    /// How many of `notes` the text output puts above the rows.
    notes_before_rows: usize,
}

impl ProfileList {
    fn new() -> Self {
        Self {
            owned: true,
            interrupted_switch: false,
            changes: "ready",
            rows: Vec::new(),
            notes: Vec::new(),
            notes_before_rows: 0,
        }
    }

    /// Add a `note: ...` line.
    fn note(&mut self, line: String) {
        self.notes.push(line);
    }

    fn print_text(&self, active: Option<&str>, assigned: &[(&String, &String)]) {
        let (before, after) = self.notes.split_at(self.notes_before_rows);
        for note in before {
            println!("{note}");
        }
        for (profile, state) in &self.rows {
            let mark = if active == Some(profile.as_str()) {
                "* "
            } else {
                "  "
            };
            println!("{mark}{profile} [{state}]");
        }
        for (app_id, profile) in assigned {
            println!("  {app_id} -> {profile}");
        }
        for note in after {
            println!("{note}");
        }
    }

    fn print_json(
        &self,
        config_path: &Path,
        active: Option<&str>,
        assigned: &[(&String, &String)],
    ) {
        let profiles: Vec<_> = self
            .rows
            .iter()
            .map(|(name, state)| {
                let (state, detail) = match state.split_once(": ") {
                    Some((state, detail)) => (state, Some(detail)),
                    None => (state.as_str(), None),
                };
                serde_json::json!({
                    "name": name,
                    "active": active == Some(name.as_str()),
                    "state": state,
                    "detail": detail,
                })
            })
            .collect();
        let assignments: Vec<_> = assigned
            .iter()
            .map(|(app_id, profile)| serde_json::json!({"app_id": app_id, "profile": profile}))
            .collect();
        let notes: Vec<&str> = self
            .notes
            .iter()
            .map(|note| note.strip_prefix("note: ").unwrap_or(note))
            .collect();
        println!(
            "{}",
            serde_json::json!({
                "schema": 1,
                "config": config_path.display().to_string(),
                "owned": self.owned,
                "interrupted_switch": self.interrupted_switch,
                "changes": self.changes,
                "active": active,
                "profiles": profiles,
                "assignments": assignments,
                "notes": notes,
            })
        );
    }
}

/// The canonical primary path a switch record is bound to; a path that
/// cannot be written on one line is refused rather than recorded wrongly.
fn journal_primary(config_path: &Path) -> Result<String> {
    let canonical = std::fs::canonicalize(config_path).map_err(|error| {
        config_error(format!(
            "could not resolve the library {}: {error}",
            config_path.display()
        ))
    })?;
    canonical
        .to_str()
        .filter(|path| !path.contains(['\n', '\r']))
        .map(str::to_owned)
        .ok_or_else(|| {
            config_error(format!(
                "the library path {} cannot be recorded for a safe profile switch",
                canonical.display()
            ))
        })
}

/// The library's exact bytes, read as evidence for settling a switch
/// (WX-1231G-04): opened without blocking (a FIFO in its place never
/// hangs a command), checked by the opened descriptor to be a regular file
/// of this user within the library size bound, then read exactly. A link
/// to the library is followed, as for loading it. Malformed TOML is still
/// read: recovery hashes bytes, not a parsed library. Any failure is a
/// refusal to settle, never taken for an edited library.
fn read_primary_snapshot(config_path: &Path) -> Result<Vec<u8>> {
    read_regular_snapshot(config_path, "library", 0)
}

/// [`read_primary_snapshot`] for any file: `what` names it in errors and
/// `flags` adds open flags (`O_NOFOLLOW` for a profile member, never read
/// through a link).
fn read_regular_snapshot(config_path: &Path, what: &str, flags: i32) -> Result<Vec<u8>> {
    let limit = wayexpand_core::limits::MAX_CONFIG_BYTES as u64;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | flags)
        .open(config_path)
        .map_err(|error| {
            config_error(format!(
                "the {what} {} could not be opened: {error}",
                config_path.display()
            ))
        })?;
    let metadata = file.metadata().map_err(|error| {
        config_error(format!(
            "the {what} {} could not be inspected: {error}",
            config_path.display()
        ))
    })?;
    if !metadata.file_type().is_file() {
        bail!("the {what} {} is not a regular file", config_path.display());
    }
    if metadata.uid() != unsafe { libc::geteuid() } {
        bail!(
            "the {what} {} is not owned by this user",
            config_path.display()
        );
    }
    if metadata.len() > limit {
        bail!(
            "the {what} {} is larger than a library may be",
            config_path.display()
        );
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            config_error(format!(
                "the {what} {} could not be read: {error}",
                config_path.display()
            ))
        })?;
    if bytes.len() as u64 > limit {
        bail!(
            "the {what} {} is larger than a library may be",
            config_path.display()
        );
    }
    Ok(bytes)
}

/// The digest of the library on disk now; `None` when it cannot be read
/// as evidence.
fn primary_digest(config_path: &Path) -> Option<String> {
    read_primary_snapshot(config_path)
        .ok()
        .map(|bytes| library_digest(&bytes))
}

/// A profile a marker may name after recovery: a regular file of this
/// user, not a link (WX-1230F-04).
fn recoverable_profile(root: &Path, name: &str) -> Result<()> {
    validate_profile_name(name)?;
    // The same member rule as switch (WX-1230F-04, -07).
    if !profile_member_exists(&root.join(format!("{name}.toml")))? {
        bail!("profile {name} does not exist; nothing was changed");
    }
    Ok(())
}

fn library_digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Replace `path` with `bytes` durably: a private temporary file, synced,
/// renamed over it, and the directory synced.
fn write_private_file(path: &Path, bytes: &[u8], what: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| config_error(format!("{what} has no parent")))?;
    let temporary = parent.join(format!(
        ".{}-{}-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("state"),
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
        .map_err(|error| config_error(format!("could not create {what}: {error}")))?;
    use std::io::Write;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&temporary);
        return Err(config_error(format!("could not write {what}: {error}")));
    }
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(config_error(format!("could not commit {what}: {error}")));
    }
    sync_directory(parent)
}

/// Create `path` with `bytes` durably, never replacing anything already
/// there: the file is written and synced under a temporary name, then
/// linked into place, which fails if the name exists.
fn create_private_file(path: &Path, bytes: &[u8], what: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| config_error(format!("{what} has no parent")))?;
    let temporary = parent.join(format!(
        ".new-{}-{}",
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
        .map_err(|error| config_error(format!("could not create {what}: {error}")))?;
    use std::io::Write;
    let linked = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::hard_link(&temporary, path));
    let _ = std::fs::remove_file(&temporary);
    match linked {
        Ok(()) => {}
        // A filesystem without hard links (vfat, some FUSE and network
        // mounts): create the name itself, exclusively, and write there.
        // Never a replacement; a failure part way removes what it made.
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::EPERM | libc::ENOTSUP | libc::EXDEV | libc::EMLINK)
            ) =>
        {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)
                .map_err(|error| config_error(format!("could not create {what}: {error}")))?;
            if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
                let _ = std::fs::remove_file(path);
                return Err(config_error(format!("could not create {what}: {error}")));
            }
        }
        Err(error) => return Err(config_error(format!("could not create {what}: {error}"))),
    }
    sync_directory(parent)
}

fn sync_directory(directory: &Path) -> Result<()> {
    std::fs::File::open(directory)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| config_error(format!("could not sync profiles directory: {error}")))
}

fn write_switch_journal(root: &Path, journal: &SwitchJournal) -> Result<()> {
    write_private_file(
        &root.join(SWITCH_JOURNAL_FILE),
        journal.encode().as_bytes(),
        "profile switch record",
    )
}

fn remove_switch_journal(root: &Path) -> Result<()> {
    match std::fs::remove_file(root.join(SWITCH_JOURNAL_FILE)) {
        Ok(()) => sync_directory(root),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(config_error(format!(
            "could not remove the profile switch record: {error}"
        ))),
    }
}

/// Read the switch record without following links, as a private regular
/// file of this user; `None` when there is none.
fn read_switch_journal(root: &Path) -> Result<Option<SwitchJournal>> {
    let path = root.join(SWITCH_JOURNAL_FILE);
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(config_error(format!(
                "could not open the profile switch record {}: {error}",
                path.display()
            )))
        }
    };
    let metadata = file.metadata().map_err(|error| {
        config_error(format!(
            "could not inspect the profile switch record: {error}"
        ))
    })?;
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.len() > MAX_SWITCH_JOURNAL_BYTES
    {
        bail!(
            "the profile switch record {} is not a private file of this user; inspect it, then remove it",
            path.display()
        );
    }
    let mut text = String::new();
    file.take(MAX_SWITCH_JOURNAL_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| {
            config_error(format!("could not read the profile switch record: {error}"))
        })?;
    SwitchJournal::decode(&text).map(Some).ok_or_else(|| {
        config_error(format!(
            "the profile switch record {} is unreadable; run `wayexpand profile recover <name>` naming the profile the current library belongs to",
            path.display()
        ))
    })
}

/// Point the marker at `profile`, or remove it for none.
fn set_profile_marker(active_path: &Path, config_path: &Path, profile: Option<&str>) -> Result<()> {
    write_profile_active(active_path, config_path, profile)
}

/// Finish or undo a switch that was interrupted between replacing the
/// primary library and committing the marker (WX-1230E-03). The primary
/// library decides: still the old library, the switch is undone; already
/// the new one, it is finished. Anything else was edited since, and which
/// profile those edits belong to cannot be told: nothing is changed and
/// the user is asked. Idempotent; called under the profiles lock.
fn settle_interrupted_switch(
    root: &Path,
    active_path: &Path,
    config_path: &Path,
) -> Result<Option<String>> {
    // Only the directory's owner gets here (WX-1231G-01), and only it
    // ever writes a record: the record is this library's, whatever path
    // it was written under (a link since replaced, a rename).
    let Some(journal) = read_switch_journal(root)? else {
        return Ok(None);
    };
    let (marker, note) = settle_plan(root, active_path, config_path, &journal)?;
    set_profile_marker(active_path, config_path, marker.as_deref())?;
    remove_switch_journal(root)?;
    Ok(Some(note))
}

/// How [`settle_interrupted_switch`] would settle `journal`, judged
/// without changing anything: the profile the marker is to name, and the
/// note to print. An error is a refusal that needs `profile recover`;
/// `profile list` reports it without acting (WX-1231G-03).
fn settle_plan(
    root: &Path,
    active_path: &Path,
    config_path: &Path,
    journal: &SwitchJournal,
) -> Result<(Option<String>, String)> {
    let primary = read_primary_snapshot(config_path).map_err(|error| {
        error.context(
            "an interrupted profile switch was found, but the library cannot be read to settle it; nothing was changed",
        )
    })?;
    let digest = library_digest(&primary);
    // Identical old and new libraries: the switch is finished, as asked.
    let (marker, note) = if digest == journal.after {
        (
            Some(journal.to.as_str()),
            format!(
                "note: finished an interrupted switch to profile {}",
                journal.to
            ),
        )
    } else if digest == journal.before {
        (
            journal.from.as_deref(),
            format!(
                "note: undid an interrupted switch to profile {}; {} stays active",
                journal.to,
                journal.origin_label()
            ),
        )
    } else {
        // The marker is written after the library, so a marker naming the
        // new profile usually means the switch finished and only the
        // record was left. It is not proof (a marker write that failed
        // after landing, with its rollback failing too, leaves the same
        // marker over the old library), so it only guides the user.
        let hint = match read_profile_active(active_path) {
            Ok(Some(marker)) if marker == journal.to => format!(
                " The active profile is already marked as {}, so the switch most likely finished before the library was edited; if so, run `wayexpand profile recover {}`.",
                journal.to, journal.to
            ),
            _ => String::new(),
        };
        bail!(
            "a switch from {} to profile {} was interrupted, and the library has been edited since, so which profile it belongs to cannot be told. Nothing was changed. Run `wayexpand profile recover {}` or `wayexpand profile recover {}` naming the profile the current library belongs to; no profile is overwritten.{hint}",
            journal.origin_label(),
            journal.to,
            journal.from.as_deref().unwrap_or("--no-active"),
            journal.to
        );
    };
    // The marker may name only a profile that is really there.
    if let Some(name) = marker {
        recoverable_profile(root, name).map_err(|error| {
            error.context("the interrupted profile switch cannot be settled automatically; run `wayexpand profile recover <name>` or `--no-active`")
        })?;
    }
    Ok((marker.map(str::to_owned), note))
}

/// `wayexpand profile recover <name>`: say which profile the current
/// library belongs to after an interrupted switch. Only the marker and the
/// record change; no library or profile is written.
fn recover_switch_command(
    root: &Path,
    active_path: &Path,
    config_path: &Path,
    name: &str,
    discard_unreadable_record: bool,
) -> Result<()> {
    // `--no-active` (never a profile name) means no profile; a profile
    // called `none` stays an ordinary profile (WX-1230F-04).
    let chosen = (name != "--no-active").then_some(name);
    let shown = |candidate: Option<&str>| candidate.unwrap_or("--no-active").to_owned();
    // A profile that may own the library but is gone: recovering it saves
    // the library as that profile, which overwrites nothing.
    let mut restore = None;
    // The library as recovery judged it (WX-1231G-04): its owner is
    // decided from this snapshot, a restored profile is saved from it, and
    // the library must still hold it when the marker is written.
    let mut snapshot: Option<Vec<u8>> = None;
    match read_switch_journal(root) {
        Ok(Some(journal)) => {
            // The owner's record (see settle_interrupted_switch).
            let switch = format!("{} and {}", shown(journal.from.as_deref()), journal.to);
            // Which profiles may own the library: an unedited library holds
            // exactly one side's content, and naming the other would let the
            // next switch save it over that profile. A library edited since
            // (it matches neither) may be either's.
            let bytes = read_primary_snapshot(config_path).map_err(|error| {
                error.context(
                    "the current library cannot be read, so which profile it belongs to cannot be judged; restore access to it and run recover again. Nothing was changed",
                )
            })?;
            let digest = Some(library_digest(&bytes));
            snapshot = Some(bytes);
            let is_before = digest.as_deref() == Some(journal.before.as_str());
            let is_after = digest.as_deref() == Some(journal.after.as_str());
            let owners = match (is_before, is_after) {
                (true, false) => vec![journal.from.clone()],
                (false, true) => vec![Some(journal.to.clone())],
                _ => vec![journal.from.clone(), Some(journal.to.clone())],
            };
            if !owners.iter().any(|owner| owner.as_deref() == chosen) {
                match owners.as_slice() {
                    [only] => bail!(
                        "the current library still holds the content of {} unchanged, so it belongs to that one: run `wayexpand profile recover {}`. Nothing was changed",
                        shown(only.as_deref()),
                        shown(only.as_deref())
                    ),
                    _ => bail!(
                        "the interrupted switch was between {switch}; name one of them. Nothing was changed"
                    ),
                }
            }
            // A possible owner that is gone or no longer a regular file:
            // the library may be its only copy. Only naming it is accepted,
            // and that saves the library as that profile, which replaces
            // nothing. Marking the present side instead would let the next
            // switch save the library over that profile's own, and no
            // profile would give the library up.
            let missing: Vec<&String> = owners
                .iter()
                .flatten()
                .filter(|name| recoverable_profile(root, name).is_err())
                .collect();
            match chosen {
                Some(name) if missing.iter().any(|missing| *missing == name) => {
                    validate_profile_name(name)?;
                    restore = Some(name);
                }
                _ if !missing.is_empty() => bail!(
                    "profile {} of the interrupted switch ({switch}) is missing or not a regular file, and the current library may be its only copy, so it is never given up or saved over another profile: run `wayexpand profile recover {}` to save the library as that profile. If the edits were really another profile's, you can then copy that file over it. Nothing was changed",
                    missing[0],
                    missing[0]
                ),
                _ => {}
            }
        }
        Ok(None) => {
            println!("no interrupted profile switch to recover");
            return Ok(());
        }
        // An unreadable record says neither which library nor which
        // profiles it was about: only a deliberate choice discards it.
        Err(error) if discard_unreadable_record => {
            if let Some(chosen) = chosen {
                recoverable_profile(root, chosen)?;
            }
            eprintln!("warning: discarding an unreadable profile switch record: {error:#}");
        }
        Err(error) => {
            return Err(error.context(
                "the profile switch record is unreadable; if you are sure which profile the current library belongs to, run `wayexpand profile recover <name> --discard-unreadable-record` (or `--no-active`). The library itself is not changed",
            ))
        }
    }
    // The library must still be what recovery judged.
    if let Some(judged) = &snapshot {
        if read_primary_snapshot(config_path).ok().as_ref() != Some(judged) {
            bail!("the library changed while recovering; run recover again. Nothing was changed");
        }
    }
    if let Some(name) = restore {
        let library = snapshot.clone().unwrap_or_default();
        create_private_file(
            &root.join(format!("{name}.toml")),
            &library,
            &format!("profile {name}"),
        )
        .map_err(|error| {
            error.context(format!(
                "profile {name} could not be saved from the current library; if something else is at its path, move it aside and run recover again. Nothing else was changed"
            ))
        })?;
    }
    set_profile_marker(active_path, config_path, chosen)?;
    remove_switch_journal(root)?;
    match (chosen, restore) {
        (Some(name), Some(_)) => {
            println!("profile {name} was saved from the current library and is active")
        }
        (Some(name), None) => {
            println!("profile {name} is active; the current library is its live copy")
        }
        (None, _) => println!("no profile is active; the current library is unchanged"),
    }
    Ok(())
}

// Test-only interruption points in a switch: returning here skips every
// later step and every rollback, as a crash would.
#[cfg(test)]
thread_local! {
    // Runs once between `create`'s existence check and its commit.
    static BEFORE_CREATE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    // Runs once just before the primary is replaced (a concurrent save).
    static BEFORE_ACTIVATION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    static PROFILE_FAULT: std::cell::RefCell<Option<&'static str>> =
        const { std::cell::RefCell::new(None) };
}

fn fault_point(_name: &'static str) -> Result<()> {
    #[cfg(test)]
    if PROFILE_FAULT.with(|fault| *fault.borrow() == Some(_name)) {
        bail!("simulated interruption at {_name}");
    }
    // A real crash for the integration tests: debug builds only, so a
    // release build never honours it. abort() runs no destructor and no
    // rollback, as a power loss or SIGKILL would.
    #[cfg(debug_assertions)]
    if std::env::var_os("WAYEXPAND_TEST_PROFILE_CRASH").is_some_and(|point| point == _name) {
        std::process::abort();
    }
    Ok(())
}

/// Profile libraries are real files of this user directly in the secured
/// profiles directory (WX-1230E-09). A symbolic link (to another library,
/// perhaps outside it) or any other kind of file is refused, never read through or
/// written through: a checkpoint through a link would overwrite whatever it
/// points at. `Ok(false)` when there is no such file yet.
fn profile_member_exists(path: &Path) -> Result<bool> {
    // One rule with the daemon and IBus loaders (WX-1230F-07).
    match wayexpand_core::profile_member_identity(path) {
        Ok(_) => Ok(true),
        Err(wayexpand_core::ConfigError::Read { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(false)
        }
        Err(
            wayexpand_core::ConfigError::NotRegular { .. }
            | wayexpand_core::ConfigError::InsecureOwner { .. },
        ) => Err(config_error(format!(
            "profile {} must be a regular file of this user, not a symbolic link or another kind of file; replace it with a copy of the library it should hold",
            path.display()
        ))),
        Err(error) => Err(config_error(format!(
            "could not inspect profile {}: {}",
            path.display(),
            error.safe_summary()
        ))),
    }
}

/// Save the current library as `profile`'s checkpoint. Only a valid,
/// unreserved name is written, so the assignment file can never be
/// recreated as a library (WX-1229D-03).
fn checkpoint_profile(root: &Path, profile: &str, source: &str) -> Result<()> {
    validate_profile_name(profile)?;
    let target = root.join(format!("{profile}.toml"));
    let exists = profile_member_exists(&target)?;
    Config::parse(source).map_err(|error| {
        config_error(format!(
            "could not checkpoint active profile: {}",
            error.safe_summary()
        ))
    })?;
    if exists {
        preserve_outside_checkpoint_edit(root, profile, &target, source)?;
    }
    // Not `Config::save_atomic_text`, which resolves links (the primary may
    // be one): a private file renamed onto the profile's own name replaces
    // a link swapped in after the check above instead of writing through it
    // (WX-1230F-07). Called under the profiles lock.
    write_private_file(&target, source.as_bytes(), "profile checkpoint")?;
    record_checkpoint_base(root, profile, source.as_bytes())
}

/// WX-1231G-02: the active profile's saved copy is about to be replaced by
/// the current library. If something other than wayexpand changed that
/// file since wayexpand last wrote or activated it, keep that version as a
/// new profile first, so neither edit is lost. Nothing is merged. With no
/// record for this profile (an older release activated it) an outside
/// edit cannot be told from the checkpoint's normal lag behind the
/// library, and the checkpoint is replaced as before.
fn preserve_outside_checkpoint_edit(
    root: &Path,
    profile: &str,
    target: &Path,
    source: &str,
) -> Result<()> {
    let Some((recorded, digests)) = read_checkpoint_base(root) else {
        return Ok(());
    };
    if recorded != profile {
        return Ok(());
    }
    let saved = read_regular_snapshot(target, "profile", libc::O_NOFOLLOW).map_err(|error| {
        error.context(format!(
            "profile {profile}'s saved copy could not be read to check it for outside edits; nothing was changed"
        ))
    })?;
    if digests.contains(&library_digest(&saved)) || saved == source.as_bytes() {
        return Ok(());
    }
    let copy = fault_point("before-edit-copy")
        .and_then(|()| create_profile_copy(root, &format!("{profile}-edited"), &saved))
        .map_err(|error| {
        error.context(format!(
            "profile {profile}'s saved copy was changed outside wayexpand, and that version could not be kept; nothing was changed. Copy {} somewhere safe, then try again",
            target.display()
        ))
    })?;
    eprintln!(
        "note: profile {profile}'s saved copy was changed outside wayexpand since it was activated; that version was kept as profile {copy}, and {profile} now holds the current library"
    );
    Ok(())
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

/// Save a library that belongs to no profile as a new profile
/// `unsaved-<seconds>` (created, never replacing anything), unless an
/// existing profile already holds exactly these bytes. Returns its name.
fn preserve_unsaved_library(root: &Path, source: &str) -> Result<Option<String>> {
    let entries = std::fs::read_dir(root)
        .map_err(|error| config_error(format!("could not list profiles: {error}")))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if wayexpand_core::is_profile_library_file(&path)
            && std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file())
            && std::fs::read(&path).is_ok_and(|bytes| bytes == source.as_bytes())
        {
            return Ok(None);
        }
    }
    create_profile_copy(root, "unsaved", source.as_bytes())
        .map(Some)
        .map_err(|error| {
            error.context("could not save the library without a profile; nothing was changed")
        })
}

/// Create a new profile `<prefix>-<seconds>` (a counter added if that is
/// taken) holding `bytes`, never replacing anything. `prefix` is cut so
/// the name stays within the profile-name limit. Returns its name.
fn create_profile_copy(root: &Path, prefix: &str, bytes: &[u8]) -> Result<String> {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    // 32 characters: the prefix, "-", up to 20 digits of seconds, "-99".
    let room = 32usize.saturating_sub(format!("-{seconds}-99").len());
    let prefix = prefix[..prefix.len().min(room)].trim_end_matches('-');
    for attempt in 0..100u32 {
        let name = if attempt == 0 {
            format!("{prefix}-{seconds}")
        } else {
            format!("{prefix}-{seconds}-{attempt}")
        };
        validate_profile_name(&name)?;
        let path = root.join(format!("{name}.toml"));
        if std::fs::symlink_metadata(&path).is_ok() {
            continue;
        }
        create_private_file(&path, bytes, &format!("profile {name}"))?;
        return Ok(name);
    }
    bail!("no free profile name was found")
}

/// Records what the active profile's saved copy held when wayexpand last
/// wrote or activated it (WX-1231G-02), so a later checkpoint can tell
/// an edit made to that file by something else (a sync tool, a second
/// editor) from its own earlier write.
const CHECKPOINT_BASE_FILE: &str = ".checkpoint-base";
const CHECKPOINT_BASE_HEADER: &str = "wayexpand-checkpoint-base 1";

/// A loader's first read of a profile without snippet IDs writes them in
/// (the daemon's and the IBus engine's for an assigned profile); that
/// rewrite is recorded too, as `migrated=`, so it is not taken for an
/// outside edit.
fn record_checkpoint_base(root: &Path, profile: &str, bytes: &[u8]) -> Result<()> {
    let migrated = std::str::from_utf8(bytes)
        .ok()
        .and_then(|source| {
            Config::legacy_id_migration_text(source, &root.join(format!("{profile}.toml")))
        })
        .map(|text| library_digest(text.as_bytes()))
        .unwrap_or_default();
    write_private_file(
        &root.join(CHECKPOINT_BASE_FILE),
        format!(
            "{CHECKPOINT_BASE_HEADER}\nprofile={profile}\nsha256={}\nmigrated={migrated}\n",
            library_digest(bytes)
        )
        .as_bytes(),
        "profile checkpoint record",
    )
}

fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The recorded profile and digest; `None` when there is no usable record
/// (none yet, written by nothing this release knows, unreadable), which
/// only means an outside edit cannot be recognised.
fn read_checkpoint_base(root: &Path) -> Option<(String, Vec<String>)> {
    let bytes = read_regular_snapshot(
        &root.join(CHECKPOINT_BASE_FILE),
        "profile checkpoint record",
        libc::O_NOFOLLOW,
    )
    .ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let rest = text
        .strip_prefix(CHECKPOINT_BASE_HEADER)?
        .strip_prefix('\n')?
        .strip_suffix('\n')?;
    let mut lines = rest.split('\n');
    let profile = lines.next()?.strip_prefix("profile=")?;
    let digest = lines.next()?.strip_prefix("sha256=")?;
    let migrated = lines.next()?.strip_prefix("migrated=")?;
    if lines.next().is_some()
        || wayexpand_core::profile_name_problem(profile).is_some()
        || !is_digest(digest)
        || !(migrated.is_empty() || is_digest(migrated))
    {
        return None;
    }
    let mut digests = vec![digest.to_owned()];
    if !migrated.is_empty() {
        digests.push(migrated.to_owned());
    }
    Some((profile.to_owned(), digests))
}

/// Read the marker (owner-bound or legacy) through core's guarded read
/// and classify its profile name (WX-1229D-02, WX-1231G-01).
fn read_active_marker(path: &Path) -> Result<ActiveMarker> {
    classify_marker(read_marker(path)?.and_then(|marker| marker.profile))
}

fn read_marker(path: &Path) -> Result<Option<wayexpand_core::ProfileMarker>> {
    wayexpand_core::read_profile_marker(path).map_err(config_error)
}

fn classify_marker(profile: Option<String>) -> Result<ActiveMarker> {
    let Some(name) = profile else {
        return Ok(ActiveMarker::None);
    };
    if wayexpand_core::RESERVED_PROFILE_NAMES.contains(&name.as_str()) {
        return Ok(ActiveMarker::Reserved(name));
    }
    validate_profile_name(&name)?;
    Ok(ActiveMarker::Profile(name))
}

/// Why `config_path` may not change this profiles directory, if it may
/// not (WX-1231G-01, the rule of `wayexpand_core::profile_ownership`).
fn owner_problem(config_path: &Path) -> Option<String> {
    let name = config_path.display();
    match wayexpand_core::profile_ownership(config_path) {
        Ok(wayexpand_core::ProfileOwnership::Ours) => None,
        Ok(wayexpand_core::ProfileOwnership::Other(owner)) => Some(format!(
            "these profiles belong to another library ({owner}) beside {name}, not to it. Profiles are kept per library directory: use that library, or keep this library in its own directory. If that library was renamed to this one, or is gone for good, run `wayexpand profile claim` with this library"
        )),
        Ok(wayexpand_core::ProfileOwnership::Unattributed(other)) => Some(format!(
            "which library these profiles belong to is not recorded (an older release, or none yet), and another library ({other}) is beside {name}. Run `wayexpand profile claim` with the library they belong to"
        )),
        Err(error) => Some(error),
    }
}

/// Refuse a change by a library that does not own the directory, and bind
/// an unbound directory to this library, keeping a legacy marker's
/// profile (WX-1231G-01). With `tolerate_unreadable`, a marker that cannot
/// be read does not stop the caller (recovery rewrites it). Called under
/// the profiles lock.
fn ensure_profile_owner(
    active_path: &Path,
    config_path: &Path,
    tolerate_unreadable: bool,
) -> Result<()> {
    let marker = match read_marker(active_path) {
        Ok(marker) => marker,
        // Whose the directory is cannot be read: recovery may rewrite it
        // when this library wrote the pending switch record (only the
        // owner switches), or no other library is beside it.
        Err(error) if tolerate_unreadable => {
            let root = active_path.parent().unwrap_or_else(|| Path::new("."));
            let switched_here = read_switch_journal(root)
                .ok()
                .flatten()
                .is_some_and(|journal| {
                    journal_primary(config_path).is_ok_and(|ours| ours == journal.primary)
                });
            return match wayexpand_core::other_snippet_library_beside(config_path) {
                Some(other) if !switched_here => Err(error.context(format!(
                    "and another library ({other}) is beside this one, so whose these profiles are cannot be told. Repair or remove {} by hand. Nothing was changed",
                    active_path.display()
                ))),
                _ => Ok(()),
            };
        }
        Err(error) => return Err(error),
    };
    if let Some(problem) = owner_problem(config_path) {
        return Err(config_error(format!("{problem}. Nothing was changed")));
    }
    match marker {
        Some(wayexpand_core::ProfileMarker { owner: Some(_), .. }) => Ok(()),
        // Unbound and ours: bind it now, keeping a legacy marker's name
        // (a reserved one is repaired afterwards, owner kept).
        Some(wayexpand_core::ProfileMarker {
            owner: None,
            profile,
        }) => write_profile_active(active_path, config_path, profile.as_deref()),
        None => write_profile_active(active_path, config_path, None),
    }
}

/// `wayexpand profile claim`: make `config_path` the owner of its
/// profiles directory (WX-1231G-01). A directory bound to another library
/// is claimed only once that library's file is gone (renamed or deleted);
/// an unbound one (an older release's, or one whose marker cannot be read,
/// with `--no-active`) is claimed on the user's word, which is what this
/// command is. The active profile is kept only when this library holds
/// exactly that profile's saved content (otherwise none is active, and the
/// next switch saves the library first). A pending switch record goes with
/// the directory, settled from this library's content, or with
/// `--no-active` dropped. Claiming a directory this library owns changes
/// nothing, except that `--no-active` clears the active profile and drops a
/// pending record.
fn claim_profiles(config_path: &Path, no_active: bool) -> Result<()> {
    let root = config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("profiles");
    prepare_profile_root(&root)?;
    let _profiles_lock = lock_profiles(&root)?;
    let active_path = root.join("active");
    let library = read_primary_snapshot(config_path)
        .map_err(|error| error.context("so it cannot claim the profiles. Nothing was changed"))?;
    let ours = wayexpand_core::profile_owner_name(config_path).ok_or_else(|| {
        config_error("the library's file name cannot be recorded in the profile state".to_owned())
    })?;
    let directory = config_path.parent().unwrap_or_else(|| Path::new("."));
    let marker = match read_marker(&active_path) {
        Ok(marker) => marker,
        // An unreadable marker may hide a live owner: replaced only when
        // no other library beside this one could be it.
        Err(error) => match wayexpand_core::other_snippet_library_beside(config_path) {
            None if no_active => None,
            None => {
                return Err(error.context(
                    "run `wayexpand profile claim --no-active` to replace it. Nothing was changed",
                ))
            }
            Some(other) => {
                return Err(error.context(format!(
                    "and another library ({other}) is beside this one, which may own these profiles. Repair or remove {} by hand. Nothing was changed",
                    active_path.display()
                )))
            }
        },
    };
    match marker.as_ref().and_then(|marker| marker.owner.as_ref()) {
        Some(owner) if *owner == ours && !no_active => {
            println!(
                "{} already owns these profiles; nothing was changed",
                config_path.display()
            );
            return Ok(());
        }
        Some(owner) if *owner != ours => match std::fs::symlink_metadata(directory.join(owner)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => bail!(
                "these profiles belong to the library {owner} beside this one, which is still there; use that library. Nothing was changed"
            ),
            Err(error) => bail!(
                "these profiles belong to the library {owner}, which cannot be checked ({error}). Nothing was changed"
            ),
        },
        _ => {}
    }
    // The active profile stays only with evidence that this library is
    // its live copy: exactly its saved bytes.
    let profile = if no_active {
        None
    } else {
        match classify_marker(marker.and_then(|marker| marker.profile)) {
            Ok(ActiveMarker::Profile(name))
                if std::fs::read(root.join(format!("{name}.toml")))
                    .is_ok_and(|saved| saved == library) =>
            {
                Some(name)
            }
            _ => None,
        }
    };
    // The record goes with the directory: rebound to this library when
    // this library holds one side of that switch (then settled by content
    // at its next profile command), otherwise dropped, so recovery can
    // never name a profile this library's content is not.
    if let Some(journal) = read_switch_journal(&root)? {
        let digest = library_digest(&library);
        if no_active || (digest != journal.before && digest != journal.after) {
            remove_switch_journal(&root)?;
        } else {
            write_switch_journal(
                &root,
                &SwitchJournal {
                    primary: journal_primary(config_path)?,
                    ..journal
                },
            )?;
        }
    }
    write_profile_active(&active_path, config_path, profile.as_deref())?;
    match &profile {
        Some(name) => println!(
            "{} now owns these profiles; profile {name} stays active",
            config_path.display()
        ),
        None => println!(
            "{} now owns these profiles; no profile is active (the next switch saves the library as a profile first)",
            config_path.display()
        ),
    }
    request_reload_if_default(config_path, "the profiles are claimed");
    Ok(())
}

/// Ask the running service to reload when `config_path` is the library it
/// serves; a warning when it did not confirm.
fn request_reload_if_default(config_path: &Path, done: &str) {
    let same_as_default = std::fs::canonicalize(config_path)
        .ok()
        .zip(std::fs::canonicalize(default_config_path()).ok())
        .is_some_and(|(selected, default)| selected == default);
    if same_as_default {
        if let Err(error) = wayexpand_core::DaemonClient::from_environment()
            .and_then(|client| client.execute(wayexpand_core::DaemonOperation::Reload))
        {
            eprintln!("warning: {done}, but the daemon did not confirm a reload: {error}");
        }
    }
}

/// The active profile; a reserved name counts as none.
fn read_profile_active(path: &Path) -> Result<Option<String>> {
    Ok(match read_active_marker(path)? {
        ActiveMarker::Profile(name) => Some(name),
        ActiveMarker::None | ActiveMarker::Reserved(_) => None,
    })
}

/// Clear a marker that names a reserved profile. The caller holds the
/// profiles directory lock. The primary library, which that profile
/// served, is left as it is, so nothing is lost. An owner-bound marker
/// keeps its owner with no profile active (WX-1231G-01); a legacy marker,
/// which records no owner, is removed.
fn repair_reserved_active_marker(path: &Path) -> Result<Option<String>> {
    let Some(marker) = read_marker(path)? else {
        return Ok(None);
    };
    let ActiveMarker::Reserved(name) = classify_marker(marker.profile.clone())? else {
        return Ok(None);
    };
    let repaired = match marker.owner {
        Some(owner) => {
            let text = wayexpand_core::ProfileMarker {
                owner: Some(owner),
                profile: None,
            }
            .encode()
            .ok_or_else(|| config_error("profile state cannot be rewritten".to_owned()))?;
            return write_private_file(path, text.as_bytes(), "profile state").map(|()| Some(name));
        }
        None => std::fs::remove_file(path),
    };
    match repaired {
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
        let library = root.join("expansions.toml");
        private_write(&library, "");
        write_profile_active(&path, &library, Some("personal")).unwrap();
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
        assert_eq!(active_of(&root), "home");

        // Switching to, or assigning, a linked profile is refused too.
        std::os::unix::fs::symlink(&victim, root.join("linked.toml")).unwrap();
        assert!(run(&config, &["switch", "linked"]).is_err());
        assert!(run(&config, &["assign-app", "org.example.App", "linked"]).is_err());
        assert_eq!(std::fs::read(&config).unwrap(), primary);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), victim_text);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn run_profile(config: &Path, words: &[&str]) -> Result<()> {
        profile_command_with(
            words
                .iter()
                .map(|word| (*word).to_owned())
                .chain([config.display().to_string()]),
        )
    }

    /// The active profile the marker names ("" for none).
    fn active_of(root: &Path) -> String {
        read_profile_active(&root.join("active"))
            .unwrap()
            .unwrap_or_default()
    }

    fn private_write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn snippet(trigger: &str) -> String {
        format!("[[expansion]]\ntrigger = '{trigger}'\nreplacement = 'x'\n")
    }

    /// Profile `home` active with edits made since it was activated, and a
    /// `work` profile with its own library.
    /// A profile that does not exist is a configuration error (exit code
    /// 3), for switch and assign-app alike, as before the member checks.
    #[test]
    fn a_missing_profile_keeps_the_configuration_exit_code() {
        let (dir, config) = two_profiles();
        for words in [
            &["switch", "absent"][..],
            &["assign-app", "org.example.App", "absent"][..],
        ] {
            let error = run_profile(&config, words).unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("does not exist"), "{message}");
            assert_eq!(crate::errors::exit_code_for(&error), 3, "{words:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn two_profiles() -> (PathBuf, PathBuf) {
        let dir = temp_dir();
        let config = dir.join("expansions.toml");
        private_write(&config, &snippet(";home"));
        run_profile(&config, &["create", "home"]).unwrap();
        private_write(&dir.join("profiles/work.toml"), &snippet(";work"));
        // Edited after activation: these edits belong to `home`.
        private_write(&config, &snippet(";home-edited"));
        (dir, config)
    }

    fn interrupt_switch(config: &Path, name: &str, at: &'static str) {
        PROFILE_FAULT.with(|fault| *fault.borrow_mut() = Some(at));
        let result = run_profile(config, &["switch", name]);
        PROFILE_FAULT.with(|fault| *fault.borrow_mut() = None);
        assert!(
            format!("{:#}", result.unwrap_err()).contains("simulated interruption"),
            "{at}"
        );
    }

    /// WX-1230E-03: a switch interrupted at any point between its steps is
    /// finished or undone by the next profile change; no profile's library
    /// is lost or checkpointed over another's, and settling is idempotent.
    #[test]
    fn an_interrupted_switch_never_checkpoints_one_profile_over_another() {
        for at in [
            "after-checkpoint",
            "after-journal",
            "after-primary",
            "after-marker",
        ] {
            let (dir, config) = two_profiles();
            let root = dir.join("profiles");
            interrupt_switch(&config, "work", at);
            // Listing reports an interrupted switch and changes nothing.
            let journal = root.join(SWITCH_JOURNAL_FILE);
            let journal_before = std::fs::read(&journal).ok();
            run_profile(&config, &["list"]).unwrap();
            assert_eq!(std::fs::read(&journal).ok(), journal_before, "{at}");

            run_profile(&config, &["switch", "work"]).unwrap();
            run_profile(&config, &["switch", "home"]).unwrap();
            let read = |path: PathBuf| std::fs::read_to_string(path).unwrap();
            assert!(
                read(root.join("home.toml")).contains(";home-edited"),
                "{at}"
            );
            assert!(read(root.join("work.toml")).contains(";work"), "{at}");
            assert!(read(config.clone()).contains(";home-edited"), "{at}");
            assert_eq!(active_of(&root), "home", "{at}");
            assert!(!journal.exists(), "{at}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// A switch that wrote its marker but not its record removal, then an
    /// edit: the marker is no proof (a failed marker rollback leaves the
    /// same marker over the old library), so nothing is settled; the error
    /// names the marked profile as the likely answer.
    #[test]
    fn an_edit_after_the_marker_still_waits_but_points_at_the_marked_profile() {
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        interrupt_switch(&config, "work", "after-marker");
        private_write(&config, &snippet(";edited-after-marker"));
        let snapshot = || {
            ["home.toml", "work.toml", "active", SWITCH_JOURNAL_FILE]
                .map(|name| std::fs::read(root.join(name)).ok())
        };
        let before = snapshot();
        let error = run_profile(&config, &["switch", "home"])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("already marked as work")
                && error.contains("wayexpand profile recover work"),
            "{error}"
        );
        assert_eq!(snapshot(), before);
        run_profile(&config, &["recover", "work"]).unwrap();
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// WX-1230E-03: when the library was edited after the interruption,
    /// whose edits they are cannot be told: nothing is written until the
    /// user names the profile, and no profile is overwritten.
    #[test]
    fn an_interrupted_switch_with_later_edits_waits_for_the_user() {
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        interrupt_switch(&config, "work", "after-primary");
        private_write(&config, &snippet(";edited-after-crash"));
        let snapshot = || {
            ["home.toml", "work.toml", "active", SWITCH_JOURNAL_FILE]
                .map(|name| std::fs::read(root.join(name)).ok())
        };
        let before = snapshot();
        let error = run_profile(&config, &["switch", "home"])
            .unwrap_err()
            .to_string();
        assert!(error.contains("profile recover"), "{error}");
        assert_eq!(snapshot(), before);
        // Only the two profiles of the interrupted switch can be named.
        private_write(&root.join("other.toml"), &snippet(";other"));
        assert!(run_profile(&config, &["recover", "other"]).is_err());
        assert_eq!(snapshot(), before);
        run_profile(&config, &["recover", "work"]).unwrap();
        assert_eq!(active_of(&root), "work");
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        // The edits now belong to `work`; `home` kept its own library.
        run_profile(&config, &["switch", "home"]).unwrap();
        assert!(std::fs::read_to_string(root.join("work.toml"))
            .unwrap()
            .contains(";edited-after-crash"));
        assert!(std::fs::read_to_string(&config)
            .unwrap()
            .contains(";home-edited"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn switch_records_decode_only_what_they_encode() {
        let journal = SwitchJournal {
            primary: "/home/u/.config/wayexpand/expansions.toml".into(),
            from: None,
            to: "work".into(),
            before: "a".repeat(64),
            after: "b".repeat(64),
        };
        assert_eq!(
            SwitchJournal::decode(&journal.encode()),
            Some(journal.clone())
        );
        let named = SwitchJournal {
            from: Some("home".into()),
            ..journal.clone()
        };
        assert_eq!(SwitchJournal::decode(&named.encode()), Some(named));
        for broken in [
            String::new(),
            journal.encode().replace("to=work", "to=../x"),
            journal.encode().replace(&"a".repeat(64), "short"),
            journal.encode().replace(SWITCH_JOURNAL_HEADER, "other 1"),
            journal.encode().replace("primary=/", "primary=relative/"),
        ] {
            assert_eq!(SwitchJournal::decode(&broken), None, "{broken}");
        }
    }

    /// WX-1230F-02: an activation error after the new library landed keeps
    /// the record; the next change settles from the library, and the old
    /// profile is never checkpointed over. A refusal before any commit
    /// (library verifiably unchanged) ends the record.
    #[test]
    fn an_uncertain_activation_keeps_the_switch_record() {
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        interrupt_switch(&config, "work", "activation-uncertain");
        assert!(root.join(SWITCH_JOURNAL_FILE).exists());
        assert!(std::fs::read_to_string(&config).unwrap().contains(";work"));
        assert_eq!(active_of(&root), "home");
        run_profile(&config, &["switch", "home"]).unwrap();
        let read = |path: PathBuf| std::fs::read_to_string(path).unwrap();
        assert!(read(root.join("home.toml")).contains(";home-edited"));
        assert!(read(root.join("work.toml")).contains(";work"));
        assert!(read(config.clone()).contains(";home-edited"));
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        std::fs::remove_dir_all(dir).unwrap();

        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        interrupt_switch(&config, "work", "activation-refused");
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        assert!(std::fs::read_to_string(&config)
            .unwrap()
            .contains(";home-edited"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// WX-1231G-01: the profiles directory belongs to one library. A
    /// second library beside it never checkpoints over the first's
    /// profiles, takes over its marker or changes its assignments, with or
    /// without a pending switch record; `list` only reports the owner.
    #[test]
    fn a_second_library_never_touches_the_first_librarys_profiles() {
        let dir = temp_dir();
        let a = dir.join("expansions.toml");
        let b = dir.join("b.toml");
        private_write(&a, &snippet(";a-home"));
        run_profile(&a, &["create", "home"]).unwrap();
        private_write(&b, &snippet(";b-only"));
        private_write(&a, &snippet(";a-home-edited"));
        run_profile(&a, &["create", "spare"]).unwrap();
        run_profile(&a, &["switch", "home"]).unwrap();
        let root = dir.join("profiles");
        let read = |path: PathBuf| std::fs::read(path).unwrap();
        let home = read(root.join("home.toml"));
        let spare = read(root.join("spare.toml"));
        let marker = read(root.join("active"));
        for args in [
            &["create", "work"][..],
            &["switch", "spare"],
            &["remove", "spare"],
            &["recover", "home"],
        ] {
            let error = run_profile(&b, args).unwrap_err();
            assert!(
                format!("{error:#}").contains("another library"),
                "{args:?}: {error:#}"
            );
        }
        assert!(update_app_profile_assignment(&b, "org.example.App", Some("home")).is_err());
        assert_eq!(read(root.join("home.toml")), home);
        assert_eq!(read(root.join("spare.toml")), spare);
        assert_eq!(read(root.join("active")), marker);
        assert!(!root.join("work.toml").exists());
        assert!(std::fs::read_to_string(&b).unwrap().contains(";b-only"));
        // The runtime serves none of these profiles for the second library.
        assert!(matches!(
            wayexpand_core::ProfileAssignments::load_for_primary(&b),
            Err(wayexpand_core::ProfileAssignmentsError::ForeignOwner { .. })
        ));
        assert!(wayexpand_core::ProfileAssignments::load_for_primary(&a).is_ok());
        // `list` with the second library changes nothing and marks nothing.
        run_profile(&b, &["list"]).unwrap();
        assert_eq!(read(root.join("active")), marker);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// WX-1231G-04: recovery reads the library only as a regular file of
    /// this user within the size bound, never blocking; a library that
    /// cannot be read is never taken for an edited one, and nothing
    /// changes.
    #[test]
    fn recovery_refuses_a_library_it_cannot_read_as_evidence() {
        type Replace = fn(&Path);
        let cases: [(&str, Replace); 3] = [
            ("directory", |path| std::fs::create_dir(path).unwrap()),
            ("fifo", |path| {
                let name = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(
                    path.as_os_str(),
                ))
                .unwrap();
                assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            }),
            ("oversized", |path| {
                let file = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(path)
                    .unwrap();
                file.set_len(wayexpand_core::limits::MAX_CONFIG_BYTES as u64 + 1)
                    .unwrap();
            }),
        ];
        for (label, replace) in cases {
            let (dir, config) = two_profiles();
            let root = dir.join("profiles");
            interrupt_switch(&config, "work", "after-primary");
            std::fs::remove_file(&config).unwrap();
            replace(&config);
            let snapshot = |root: &Path| {
                (
                    active_of(root),
                    std::fs::read(root.join(SWITCH_JOURNAL_FILE)).unwrap(),
                    std::fs::read(root.join("home.toml")).unwrap(),
                    std::fs::read(root.join("work.toml")).unwrap(),
                )
            };
            let before = snapshot(&root);
            let (sender, receiver) = std::sync::mpsc::channel();
            let worker_config = config.clone();
            std::thread::spawn(move || {
                let recovered = run_profile(&worker_config, &["recover", "home"]).is_err()
                    && run_profile(&worker_config, &["recover", "work"]).is_err()
                    && run_profile(&worker_config, &["switch", "home"]).is_err();
                let _ = sender.send(recovered);
            });
            assert_eq!(
                receiver.recv_timeout(std::time::Duration::from_secs(10)),
                Ok(true),
                "{label}: every command refuses, without blocking"
            );
            assert_eq!(snapshot(&root), before, "{label}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// WX-1231G-04: a switch record is exactly what `encode` writes.
    #[test]
    fn a_switch_record_is_parsed_exactly() {
        let journal = SwitchJournal {
            primary: "/home/u/.config/wayexpand/expansions.toml".into(),
            from: Some("home".into()),
            to: "work".into(),
            before: "a".repeat(64),
            after: "b".repeat(64),
        };
        let text = journal.encode();
        assert_eq!(SwitchJournal::decode(&text), Some(journal.clone()));
        assert_eq!(SwitchJournal::decode(&text.replace('\n', "\r\n")), None);
        assert_eq!(SwitchJournal::decode(text.trim_end_matches('\n')), None);
        assert_eq!(SwitchJournal::decode(&format!("{text}extra\n")), None);
        let carriage = SwitchJournal {
            primary: "/home/u/lib\r.toml".into(),
            ..journal
        };
        assert_eq!(SwitchJournal::decode(&carriage.encode()), None);
    }

    /// WX-1231G-05: `create` never replaces a file or link that appears
    /// at the profile's name after its existence check.
    #[test]
    fn create_never_replaces_what_appears_at_the_name() {
        for link in [false, true] {
            let (dir, config) = two_profiles();
            let root = dir.join("profiles");
            let victim = dir.join("victim.toml");
            private_write(&victim, &snippet(";victim"));
            let target = root.join("fresh.toml");
            let planted_victim = victim.clone();
            BEFORE_CREATE.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    if link {
                        std::os::unix::fs::symlink(&planted_victim, &target).unwrap();
                    } else {
                        private_write(&target, &snippet(";competing"));
                    }
                }));
            });
            assert!(run_profile(&config, &["create", "fresh"]).is_err());
            assert!(std::fs::read_to_string(&victim)
                .unwrap()
                .contains(";victim"));
            let fresh = root.join("fresh.toml");
            if link {
                assert!(std::fs::symlink_metadata(&fresh)
                    .unwrap()
                    .file_type()
                    .is_symlink());
            } else {
                assert!(std::fs::read_to_string(&fresh)
                    .unwrap()
                    .contains(";competing"));
            }
            assert_eq!(active_of(&root), "home");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// WX-1231G-02: a switch with no active profile keeps the library
    /// as a profile of its own instead of replacing its only copy, unless a
    /// profile already holds exactly the same bytes.
    #[test]
    fn a_switch_without_an_active_profile_keeps_the_library() {
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        run_profile(&config, &["claim", "--no-active"]).unwrap();
        private_write(&config, &snippet(";never-saved"));
        run_profile(&config, &["switch", "work"]).unwrap();
        let saved: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("unsaved-") && name.ends_with(".toml"))
            .collect();
        assert_eq!(saved.len(), 1, "{saved:?}");
        assert!(std::fs::read_to_string(root.join(&saved[0]))
            .unwrap()
            .contains(";never-saved"));
        assert_eq!(active_of(&root), "work");
        // Identical to an existing profile: nothing extra is saved.
        run_profile(&config, &["claim", "--no-active"]).unwrap();
        std::fs::copy(root.join(&saved[0]), &config).unwrap();
        run_profile(&config, &["switch", "home"]).unwrap();
        let count = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("unsaved-"))
            .count();
        assert_eq!(count, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The one trigger a test library holds (loading adds snippet IDs, so
    /// the text itself changes).
    fn trigger_in(path: impl AsRef<Path>) -> String {
        let text = std::fs::read_to_string(path).unwrap();
        text.lines()
            .find_map(|line| line.strip_prefix("trigger = '"))
            .and_then(|rest| rest.strip_suffix('\''))
            .unwrap()
            .to_owned()
    }

    fn edited_copies(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("-edited-") && name.ends_with(".toml"))
            .collect();
        names.sort();
        names
    }

    /// WX-1231G-02: a switch replaces the outgoing profile's saved copy
    /// with the current library. A version of that file written by
    /// something else since wayexpand last wrote or activated it is kept as
    /// a new profile first; the checkpoint's ordinary lag behind the
    /// library, a missing checkpoint and an outside edit identical to the
    /// library keep nothing extra. If the copy cannot be kept, nothing is
    /// changed.
    #[test]
    fn an_outside_edit_to_the_active_checkpoint_is_kept() {
        // Ordinary lag: `home.toml` still holds what `create` saved.
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        run_profile(&config, &["switch", "work"]).unwrap();
        assert!(edited_copies(&root).is_empty());
        assert_eq!(trigger_in(root.join("home.toml")), ";home-edited");
        std::fs::remove_dir_all(dir).unwrap();

        // An outside edit, then a second one after the round trip.
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        private_write(&root.join("home.toml"), &snippet(";synced"));
        run_profile(&config, &["switch", "work"]).unwrap();
        let copies = edited_copies(&root);
        assert_eq!(copies.len(), 1, "{copies:?}");
        assert!(copies[0].starts_with("home-edited-"), "{copies:?}");
        assert_eq!(trigger_in(root.join(&copies[0])), ";synced");
        assert_eq!(trigger_in(root.join("home.toml")), ";home-edited");
        assert_eq!(active_of(&root), "work");
        assert_eq!(trigger_in(&config), ";work");
        // Back to home: the switch to work recorded work's saved copy, and
        // home's is what the switch wrote, so nothing more is kept.
        run_profile(&config, &["switch", "home"]).unwrap();
        assert_eq!(edited_copies(&root).len(), 1);
        assert_eq!(trigger_in(&config), ";home-edited");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        private_write(&root.join("home.toml"), &snippet(";synced-again"));
        run_profile(&config, &["switch", "work"]).unwrap();
        let copies = edited_copies(&root);
        assert_eq!(copies.len(), 2, "{copies:?}");
        let kept: Vec<String> = copies
            .iter()
            .map(|name| trigger_in(root.join(name)))
            .collect();
        assert!(kept.contains(&";synced".to_owned()), "{kept:?}");
        assert!(kept.contains(&";synced-again".to_owned()), "{kept:?}");
        std::fs::remove_dir_all(dir).unwrap();

        // A loader's ID migration of the saved copy (an assigned profile's
        // first load) is wayexpand's own rewrite, not an outside edit.
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        run_profile(&config, &["switch", "work"]).unwrap();
        let before = std::fs::read(root.join("work.toml")).unwrap();
        Config::load(root.join("work.toml")).unwrap();
        assert_ne!(std::fs::read(root.join("work.toml")).unwrap(), before);
        run_profile(&config, &["switch", "home"]).unwrap();
        assert!(edited_copies(&root).is_empty());
        std::fs::remove_dir_all(dir).unwrap();

        // The library's installation settings are carried into the profile
        // it switches to; that carried text is not the file's bytes, so it
        // must not be recorded as what the file held.
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        let mut library = std::fs::read_to_string(&config).unwrap();
        library.push_str("\n[settings]\nkeystroke_max_chars = 12\n");
        private_write(&config, &library);
        run_profile(&config, &["switch", "work"]).unwrap();
        private_write(&config, &snippet(";work-edited"));
        run_profile(&config, &["switch", "home"]).unwrap();
        assert!(
            edited_copies(&root).is_empty(),
            "{:?}",
            edited_copies(&root)
        );
        std::fs::remove_dir_all(dir).unwrap();

        // An outside edit identical to the library, and a missing
        // checkpoint: nothing extra.
        for case in ["identical", "missing"] {
            let (dir, config) = two_profiles();
            let root = dir.join("profiles");
            if case == "identical" {
                // After a round trip, so the library holds the snippet IDs
                // a first load adds.
                run_profile(&config, &["switch", "work"]).unwrap();
                run_profile(&config, &["switch", "home"]).unwrap();
                std::fs::copy(&config, root.join("home.toml")).unwrap();
            } else {
                std::fs::remove_file(root.join("home.toml")).unwrap();
            }
            run_profile(&config, &["switch", "work"]).unwrap();
            assert!(edited_copies(&root).is_empty(), "{case}");
            assert_eq!(trigger_in(root.join("home.toml")), ";home-edited", "{case}");
            std::fs::remove_dir_all(dir).unwrap();
        }

        // The copy cannot be kept: nothing is changed.
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        private_write(&root.join("home.toml"), &snippet(";synced"));
        PROFILE_FAULT.with(|fault| *fault.borrow_mut() = Some("before-edit-copy"));
        let result = run_profile(&config, &["switch", "work"]);
        PROFILE_FAULT.with(|fault| *fault.borrow_mut() = None);
        let message = format!("{:#}", result.unwrap_err());
        assert!(message.contains("could not be kept"), "{message}");
        assert_eq!(trigger_in(root.join("home.toml")), ";synced");
        assert_eq!(trigger_in(&config), ";home-edited");
        assert_eq!(active_of(&root), "home");
        assert!(edited_copies(&root).is_empty());
        assert!(!root.join("switch-journal").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// WX-1231G-01: an unbound directory (a legacy name-only marker, or
    /// none) is bound by the first change of a library alone in its
    /// directory, whatever its name; beside another snippet library no one
    /// takes it implicitly, and `claim` binds it only once the other
    /// library is out of the way. A marker naming a reserved profile keeps
    /// its owner when repaired.
    #[test]
    fn an_unbound_directory_is_bound_only_without_another_library_beside() {
        let dir = temp_dir();
        let a = dir.join("expansions.toml");
        let b = dir.join("b.toml");
        private_write(&a, &snippet(";a"));
        run_profile(&a, &["create", "home"]).unwrap();
        let root = dir.join("profiles");
        private_write(&b, &snippet(";b"));
        for legacy in [Some("home"), None] {
            match legacy {
                Some(name) => private_write(&root.join("active"), name),
                None => std::fs::remove_file(root.join("active")).unwrap(),
            }
            let before = std::fs::read(root.join("home.toml")).unwrap();
            for library in [&a, &b] {
                let error = run_profile(library, &["create", "work"]).unwrap_err();
                assert!(format!("{error:#}").contains("not recorded"), "{error:#}");
                assert!(run_profile(library, &["reset-assignments", "--yes"]).is_err());
                // Recovery with an unreadable marker cannot tell either.
            }
            assert_eq!(std::fs::read(root.join("home.toml")).unwrap(), before);
            match legacy {
                Some(name) => {
                    assert_eq!(std::fs::read_to_string(root.join("active")).unwrap(), name)
                }
                None => assert!(!root.join("active").exists()),
            }
            // The running service serves it as an older release did,
            // never pausing everything.
            assert!(wayexpand_core::ProfileAssignments::load_for_primary(&a).is_ok());
        }
        // An unreadable marker beside another library: recovery refuses.
        private_write(&root.join("active"), "wayexpand-profile-active 1\ngarbled");
        let error = run_profile(&a, &["recover", "home"]).unwrap_err();
        assert!(format!("{error:#}").contains("by hand"), "{error:#}");
        let error = run_profile(&b, &["claim", "--no-active"]).unwrap_err();
        assert!(format!("{error:#}").contains("by hand"), "{error:#}");
        // `claim` is the user's word: `a` takes the unbound directory with
        // `b` beside it, after which `b` is refused.
        private_write(&root.join("active"), "home");
        run_profile(&a, &["claim"]).unwrap();
        let marker = wayexpand_core::read_profile_marker(&root.join("active"))
            .unwrap()
            .unwrap();
        assert_eq!(marker.owner.as_deref(), Some("expansions.toml"));
        // `a` is exactly `home`'s saved content, so `home` stays active.
        assert_eq!(marker.profile.as_deref(), Some("home"));
        assert!(run_profile(&b, &["create", "work"]).is_err());
        assert!(run_profile(&b, &["claim"]).is_err());
        // Claiming again changes nothing, even after an edit.
        private_write(&a, &snippet(";a-edited"));
        run_profile(&a, &["claim"]).unwrap();
        assert_eq!(active_of(&root), "home");
        // `--no-active` replaces a marker with a bad name.
        private_write(&root.join("active"), "not a name!");
        run_profile(&a, &["claim", "--no-active"]).unwrap();
        assert_eq!(active_of(&root), "");
        // A custom-named library alone in its directory binds a legacy
        // marker at its first change, keeping the active profile.
        let solo = temp_dir();
        let library = solo.join("mine.toml");
        private_write(&library, &snippet(";mine"));
        run_profile(&library, &["create", "home"]).unwrap();
        private_write(&solo.join("profiles/active"), "home");
        run_profile(&library, &["create", "work"]).unwrap();
        let marker = wayexpand_core::read_profile_marker(&solo.join("profiles/active"))
            .unwrap()
            .unwrap();
        assert_eq!(marker.owner.as_deref(), Some("mine.toml"));
        // A reserved name is repaired with the owner kept.
        private_write(
            &solo.join("profiles/active"),
            "wayexpand-profile-active 1\nowner=mine.toml\nprofile=applications\n",
        );
        run_profile(&library, &["list"]).unwrap();
        run_profile(&library, &["create", "third"]).unwrap();
        let marker = wayexpand_core::read_profile_marker(&solo.join("profiles/active"))
            .unwrap()
            .unwrap();
        assert_eq!(marker.owner.as_deref(), Some("mine.toml"));
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(solo).unwrap();
    }

    /// WX-1231G-01: a first profile command beside another library binds
    /// the new directory (it holds nothing to mix up), and `claim` takes a
    /// pending switch record only when the claimer holds one side of it.
    #[test]
    fn a_new_directory_is_ours_and_claim_takes_only_records_it_matches() {
        let dir = temp_dir();
        let a = dir.join("expansions.toml");
        private_write(&a, &snippet(";a"));
        private_write(&dir.join("old.toml"), &snippet(";old"));
        run_profile(&a, &["create", "home"]).unwrap();
        let root = dir.join("profiles");
        let marker = wayexpand_core::read_profile_marker(&root.join("active"))
            .unwrap()
            .unwrap();
        assert_eq!(marker.owner.as_deref(), Some("expansions.toml"));
        std::fs::remove_dir_all(dir).unwrap();

        // The owner is gone mid-switch; a library holding neither side of
        // that switch claims: the record is dropped, not rebound.
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        interrupt_switch(&config, "work", "after-primary");
        std::fs::remove_file(&config).unwrap();
        let other = dir.join("other.toml");
        private_write(&other, &snippet(";other"));
        let work = std::fs::read(root.join("work.toml")).unwrap();
        run_profile(&other, &["claim"]).unwrap();
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        assert_eq!(active_of(&root), "");
        run_profile(&other, &["switch", "home"]).unwrap();
        assert_eq!(std::fs::read(root.join("work.toml")).unwrap(), work);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// WX-1231G-01: the owner is the library's name, not a link's target:
    /// a symlinked library replaced by a regular file (an editor's save)
    /// still owns its profiles. A marker that cannot be read does not
    /// stop recovery, which rewrites it.
    #[test]
    fn a_library_keeps_its_profiles_by_name() {
        let dir = temp_dir();
        let real = dir.join("real");
        std::fs::create_dir(&real).unwrap();
        let target = real.join("snippets.toml");
        private_write(&target, &snippet(";home"));
        let config = dir.join("expansions.toml");
        std::os::unix::fs::symlink(&target, &config).unwrap();
        run_profile(&config, &["create", "home"]).unwrap();
        // The library's own link target beside it is not another library.
        let beside = dir.join("target.toml");
        private_write(&beside, &snippet(";beside"));
        std::fs::remove_file(&config).unwrap();
        std::os::unix::fs::symlink(&beside, &config).unwrap();
        run_profile(&config, &["create", "work"]).unwrap();
        // A switch cut short, then the link replaced by a regular file:
        // its record still settles (by content) for this library.
        interrupt_switch(&config, "home", "after-primary");
        let content = std::fs::read(&config).unwrap();
        std::fs::remove_file(&config).unwrap();
        std::fs::write(&config, &content).unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(&beside).unwrap();
        run_profile(&config, &["switch", "work"]).unwrap();
        let root = dir.join("profiles");
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        assert_eq!(active_of(&root), "work");
        run_profile(&config, &["switch", "home"]).unwrap();
        // An unreadable marker during an interrupted switch.
        interrupt_switch(&config, "work", "after-primary");
        private_write(&root.join("active"), "wayexpand-profile-active 1\ngarbled");
        assert!(run_profile(&config, &["switch", "home"]).is_err());
        run_profile(&config, &["recover", "work"]).unwrap();
        assert_eq!(active_of(&root), "work");
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// WX-1231G-01: `profile claim` hands a directory to a library only
    /// when its owner is gone; a moved library keeps its active profile and
    /// settles a pending switch from its content, `--no-active` starts
    /// without one, and an owner that cannot be checked needs
    /// `--even-if-unreachable`.
    #[test]
    fn claim_hands_over_only_a_gone_owners_profiles() {
        // A live owner is never displaced.
        let (dir, _config) = two_profiles();
        let other = dir.join("other.toml");
        private_write(&other, &snippet(";other"));
        let error = run_profile(&other, &["claim"]).unwrap_err();
        assert!(format!("{error:#}").contains("still there"), "{error:#}");
        std::fs::remove_dir_all(dir).unwrap();

        // Moved, mid-switch: claimed, then the switch finishes by content.
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        interrupt_switch(&config, "work", "after-primary");
        let moved = dir.join("moved.toml");
        std::fs::rename(&config, &moved).unwrap();
        let error = run_profile(&moved, &["switch", "home"]).unwrap_err();
        assert!(format!("{error:#}").contains("profile claim"), "{error:#}");
        run_profile(&moved, &["claim"]).unwrap();
        run_profile(&moved, &["switch", "home"]).unwrap();
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        assert!(std::fs::read_to_string(&moved)
            .unwrap()
            .contains(";home-edited"));
        assert!(std::fs::read_to_string(root.join("work.toml"))
            .unwrap()
            .contains(";work"));
        std::fs::remove_dir_all(dir).unwrap();

        // Deleted: another library claims without an active profile; the
        // pending record goes and no profile is written.
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        interrupt_switch(&config, "work", "after-primary");
        std::fs::remove_file(&config).unwrap();
        let other = dir.join("other.toml");
        private_write(&other, &snippet(";other"));
        let home = std::fs::read(root.join("home.toml")).unwrap();
        let work = std::fs::read(root.join("work.toml")).unwrap();
        run_profile(&other, &["claim", "--no-active"]).unwrap();
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        assert_eq!(active_of(&root), "");
        assert_eq!(std::fs::read(root.join("home.toml")).unwrap(), home);
        assert_eq!(std::fs::read(root.join("work.toml")).unwrap(), work);
        std::fs::remove_dir_all(dir).unwrap();

        // An owner whose name is still taken (even by a link loop) is
        // still there.
        let (dir, config) = two_profiles();
        std::fs::remove_file(&config).unwrap();
        std::os::unix::fs::symlink(&config, &config).unwrap();
        let other = dir.join("other.toml");
        private_write(&other, &snippet(";other"));
        let error = run_profile(&other, &["claim"]).unwrap_err();
        assert!(format!("{error:#}").contains("still there"), "{error:#}");
        std::fs::remove_dir_all(dir).unwrap();

        // A claimer whose content is not the active profile's saved copy
        // does not keep it active, so its next switch saves it first and
        // never overwrites that profile.
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        std::fs::remove_file(&config).unwrap();
        let other = dir.join("other.toml");
        private_write(&other, &snippet(";other"));
        let home = std::fs::read(root.join("home.toml")).unwrap();
        run_profile(&other, &["claim"]).unwrap();
        assert_eq!(active_of(&root), "");
        run_profile(&other, &["switch", "work"]).unwrap();
        assert_eq!(std::fs::read(root.join("home.toml")).unwrap(), home);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// WX-1230F-04: a record is settled only against its own library; a
    /// profile named `none` is recoverable; `--no-active` means none; an
    /// unreadable record needs an explicit discard; recovery never names a
    /// missing or linked profile.
    #[test]
    fn recovery_is_bound_to_its_library_and_names_real_profiles() {
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        interrupt_switch(&config, "work", "after-primary");
        private_write(&config, &snippet(";edited-after-crash"));
        // Another library in the same directory shares profiles/.
        let other = dir.join("other.toml");
        private_write(&other, &snippet(";other"));
        let error = run_profile(&other, &["switch", "home"]).unwrap_err();
        assert!(
            format!("{error:#}").contains("another library"),
            "{error:#}"
        );
        assert!(run_profile(&other, &["recover", "work"]).is_err());
        // A library that still exists settles its own record: no discard.
        assert!(run_profile(&other, &["recover", "work", "--discard-unreadable-record"]).is_err());
        assert!(root.join(SWITCH_JOURNAL_FILE).exists());
        // With both profiles present, `--no-active` is not a candidate of
        // this switch (home -> work).
        assert!(run_profile(&config, &["recover", "--no-active"]).is_err());
        // A possible owner replaced by a link: the library is never given
        // up to no profile, and the link is never written through.
        std::fs::rename(root.join("work.toml"), dir.join("work-moved.toml")).unwrap();
        std::os::unix::fs::symlink(dir.join("work-moved.toml"), root.join("work.toml")).unwrap();
        assert!(run_profile(&config, &["recover", "--no-active"]).is_err());
        let error = run_profile(&config, &["recover", "work"]).unwrap_err();
        assert!(format!("{error:#}").contains("move it aside"), "{error:#}");
        assert!(std::fs::symlink_metadata(root.join("work.toml"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(root.join(SWITCH_JOURNAL_FILE).exists());
        assert_eq!(active_of(&root), "home");
        std::fs::remove_file(root.join("work.toml")).unwrap();
        std::fs::rename(dir.join("work-moved.toml"), root.join("work.toml")).unwrap();
        run_profile(&config, &["recover", "home"]).unwrap();
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        std::fs::remove_dir_all(dir).unwrap();

        // An unedited library names its own side: after the primary was
        // replaced it is work's, before it, home's.
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        interrupt_switch(&config, "work", "after-primary");
        let error = run_profile(&config, &["recover", "home"]).unwrap_err();
        assert!(format!("{error:#}").contains("recover work"), "{error:#}");
        assert!(root.join(SWITCH_JOURNAL_FILE).exists());
        run_profile(&config, &["recover", "work"]).unwrap();
        assert_eq!(active_of(&root), "work");
        interrupt_switch(&config, "home", "after-journal");
        assert!(run_profile(&config, &["recover", "home"]).is_err());
        run_profile(&config, &["recover", "work"]).unwrap();
        // The owner of an unedited library gone: it is saved back from the
        // library; another profile missing does not matter.
        interrupt_switch(&config, "home", "after-primary");
        let home_library = std::fs::read(&config).unwrap();
        std::fs::remove_file(root.join("home.toml")).unwrap();
        assert!(run_profile(&config, &["recover", "work"]).is_err());
        assert!(run_profile(&config, &["recover", "--no-active"]).is_err());
        run_profile(&config, &["recover", "home"]).unwrap();
        assert_eq!(std::fs::read(root.join("home.toml")).unwrap(), home_library);
        assert_eq!(active_of(&root), "home");
        interrupt_switch(&config, "work", "after-journal");
        std::fs::remove_file(root.join("work.toml")).unwrap();
        run_profile(&config, &["recover", "home"]).unwrap();
        assert!(!root.join("work.toml").exists());
        private_write(&root.join("work.toml"), &snippet(";w"));
        // Edited since, one possible owner gone: only it is accepted, saved
        // from the library, and the other profile keeps its own library.
        interrupt_switch(&config, "work", "after-primary");
        private_write(&config, &snippet(";edited"));
        std::fs::remove_file(root.join("home.toml")).unwrap();
        let work_library = std::fs::read(root.join("work.toml")).unwrap();
        assert!(run_profile(&config, &["recover", "--no-active"]).is_err());
        assert!(run_profile(&config, &["recover", "work"]).is_err());
        run_profile(&config, &["recover", "home"]).unwrap();
        assert_eq!(std::fs::read(root.join("work.toml")).unwrap(), work_library);
        assert_eq!(
            std::fs::read(root.join("home.toml")).unwrap(),
            std::fs::read(&config).unwrap()
        );
        std::fs::remove_dir_all(dir).unwrap();

        // A profile called `none` is an ordinary profile.
        let dir = temp_dir();
        let config = dir.join("expansions.toml");
        private_write(&config, &snippet(";a"));
        run_profile(&config, &["create", "none"]).unwrap();
        let root = dir.join("profiles");
        private_write(&root.join("work.toml"), &snippet(";w"));
        interrupt_switch(&config, "work", "after-primary");
        private_write(&config, &snippet(";later"));
        run_profile(&config, &["recover", "none"]).unwrap();
        assert_eq!(active_of(&root), "none");
        // An unreadable record: refused without the explicit discard.
        private_write(&root.join(SWITCH_JOURNAL_FILE), "garbage");
        assert!(run_profile(&config, &["recover", "none"]).is_err());
        assert!(run_profile(&config, &["list"]).is_ok());
        run_profile(&config, &["recover", "none", "--discard-unreadable-record"]).unwrap();
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// WX-1230F-07: the checkpoint write itself never writes through a link
    /// swapped in after the member check: it replaces the link.
    #[test]
    fn a_checkpoint_replaces_a_link_rather_than_writing_through_it() {
        let dir = temp_dir();
        let victim = dir.join("victim.toml");
        private_write(&victim, &snippet(";victim"));
        let target = dir.join("work.toml");
        std::os::unix::fs::symlink(&victim, &target).unwrap();
        write_private_file(&target, snippet(";checkpoint").as_bytes(), "test").unwrap();
        assert!(std::fs::read_to_string(&victim)
            .unwrap()
            .contains(";victim"));
        let metadata = std::fs::symlink_metadata(&target).unwrap();
        assert!(metadata.file_type().is_file());
        assert!(std::fs::read_to_string(&target)
            .unwrap()
            .contains(";checkpoint"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Review of WX-1230F-02: a save that wins the race against a switch
    /// (a plain revision conflict) activated nothing, so the record goes
    /// and the next change runs normally; the newer save stays live.
    #[test]
    fn a_switch_beaten_by_another_save_leaves_no_record() {
        let (dir, config) = two_profiles();
        let root = dir.join("profiles");
        let edited = config.clone();
        BEFORE_ACTIVATION.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                let temporary = edited.with_extension("concurrent");
                private_write(&temporary, &snippet(";concurrent"));
                std::fs::rename(&temporary, &edited).unwrap();
            }));
        });
        let error = run_profile(&config, &["switch", "work"]).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("nothing was activated"), "{message}");
        // The configuration exit code, as before the marker type.
        assert_eq!(crate::errors::exit_code_for(&error), 3, "{message}");
        assert!(!message.contains("may already hold"), "{message}");
        assert!(!root.join(SWITCH_JOURNAL_FILE).exists());
        assert!(std::fs::read_to_string(&config)
            .unwrap()
            .contains(";concurrent"));
        assert_eq!(active_of(&root), "home");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
