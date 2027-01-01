use crate::*;

impl GuiApp {
    pub(crate) fn start_profile_operation(&mut self, operation: ProfileOperation) {
        if self.profile_receiver.is_some() {
            return;
        }
        // WX-1231G-06: a switch replaces the library on disk; a save still
        // running (or waiting on a conflict) would land on the other
        // profile. Switch once it is settled.
        if matches!(
            operation,
            ProfileOperation::Switch(_) | ProfileOperation::Create(_)
        ) && self.save_unsettled()
        {
            self.status = Status::warning(
                "A save is still running or waiting to be retried; change the profile once it is saved or discarded".to_owned(),
            );
            return;
        }
        // WX-1231G-03: a change needs a list that said it would go ahead.
        if !matches!(operation, ProfileOperation::List) {
            let refusal = match self.profile_changes {
                ProfileChanges::Allowed => None,
                // An interrupted switch needing `profile recover`, or
                // another library's directory; the notes say what to do.
                ProfileChanges::Blocked => Some(
                    "Profiles cannot be changed until the problem shown under Profiles is resolved",
                ),
                ProfileChanges::Unknown => Some(
                    "Profiles cannot be changed until their list has loaded; choose Refresh under Profiles",
                ),
            };
            if let Some(refusal) = refusal {
                self.status = Status::warning(refusal.to_owned());
                return;
            }
        }
        let path = self.path.clone();
        let worker_operation = operation.clone();
        let (sender, receiver) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name("wayexpand-profile-operation".into())
            .spawn(move || {
                let mut command = std::process::Command::new(wayexpand_cli());
                command.arg("profile");
                match &worker_operation {
                    ProfileOperation::List => {
                        command.arg("list").arg("--json");
                    }
                    ProfileOperation::Switch(name) => {
                        command.arg("switch").arg(name);
                    }
                    ProfileOperation::Create(name) => {
                        command.arg("create").arg(name);
                    }
                    ProfileOperation::AssignApp { app_id, profile } => {
                        command.arg("assign-app").arg(app_id).arg(profile);
                    }
                    ProfileOperation::UnassignApp(app_id) => {
                        command.arg("unassign-app").arg(app_id);
                    }
                }
                let result = command
                    .arg(path)
                    .output()
                    .map_err(|error| format!("Could not start `wayexpand profile`: {error}"))
                    .and_then(|output| {
                        // Only the end is trimmed: a list's first row may
                        // start with its two-space (not active) prefix.
                        let stdout = String::from_utf8_lossy(&output.stdout)
                            .trim_end()
                            .to_owned();
                        if output.status.success() {
                            Ok(ProfileOutput {
                                stdout,
                                notices: profile_notices(&String::from_utf8_lossy(&output.stderr)),
                            })
                        } else {
                            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                            Err(if stderr.is_empty() {
                                format!("Profile command exited with {}", output.status)
                            } else {
                                stderr
                            })
                        }
                    });
                let _ = sender.send((worker_operation, result));
            });
        match spawned {
            Ok(_) => {
                self.profile_error = None;
                self.profile_receiver = Some(receiver);
            }
            Err(error) => {
                self.profile_changes = ProfileChanges::Unknown;
                self.profile_loaded = true;
                self.profile_error = Some(format!("Could not start profile worker: {error}"));
            }
        }
    }

    pub(crate) fn poll_profiles(&mut self, ctx: &egui::Context) {
        let Some(receiver) = self.profile_receiver.as_ref() else {
            return;
        };
        let completion = match receiver.try_recv() {
            Ok(completion) => Some(completion),
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                None
            }
            Err(mpsc::TryRecvError::Disconnected) => Some((
                ProfileOperation::List,
                Err("Profile worker stopped unexpectedly".into()),
            )),
        };
        let Some((operation, result)) = completion else {
            return;
        };
        self.profile_receiver = None;
        self.finish_profile_operation(operation, result);
    }

    /// Apply a finished profile command. Its warnings and the list's
    /// interrupted-switch advice are kept in their own fields, shown by the
    /// profile controls, so the reload status that follows a switch cannot
    /// hide them (WX-1230F-05).
    pub(crate) fn finish_profile_operation(
        &mut self,
        operation: ProfileOperation,
        result: Result<ProfileOutput, String>,
    ) {
        // WX-1230E-09: a change can be saved and still report a problem
        // (a reload the daemon did not confirm, an interrupted switch it
        // settled); show it instead of a plain success.
        let notices = match &result {
            Ok(output) if !output.notices.is_empty() => Some(output.notices.join(" ")),
            _ => None,
        };
        match (operation, result) {
            (ProfileOperation::List, Ok(output)) => {
                let listing = match parse_profile_list(&output.stdout) {
                    Ok(listing) => listing,
                    Err(error) => {
                        self.profile_changes = ProfileChanges::Unknown;
                        self.profile_loaded = true;
                        self.profile_error = Some(error.clone());
                        self.status = Status::error(error);
                        return;
                    }
                };
                // The advice stays until a list no longer reports it.
                let recovery: Vec<String> = listing
                    .notes
                    .iter()
                    .map(|note| {
                        let mut note = note.clone();
                        if let Some(first) = note.get(..1) {
                            let upper = first.to_uppercase();
                            note.replace_range(..1, &upper);
                        }
                        note
                    })
                    .collect();
                self.profile_recovery = (!recovery.is_empty()).then(|| recovery.join(" "));
                self.profiles = listing.profiles;
                self.active_profile = listing.active;
                self.profile_app_assignments = listing.assignments;
                self.profile_changes = listing.changes;
                if self.profile_app_target.is_none() {
                    self.profile_app_target = self.profiles.first().map(|entry| entry.name.clone());
                }
                self.profile_loaded = true;
                self.profile_error = None;
            }
            (ProfileOperation::Switch(name), Ok(_)) | (ProfileOperation::Create(name), Ok(_)) => {
                self.active_profile = Some(name.clone());
                self.profile_error = None;
                self.profile_notice = notices.clone();
                let result = match &notices {
                    Some(notices) => Status::warning(format!("Active profile: {name}. {notices}")),
                    None => Status::success(format!("Active profile: {name}")),
                };
                // Only a status this reload request sets is its outcome; an
                // older one (or a reload already pending, which leaves the
                // status alone) never is.
                self.status = Status::info(String::new());
                self.perform_reload();
                // The result replaces "reload running"; the notice above
                // outlasts later statuses. A reload that could not be
                // requested (an error or a full queue) stays visible: the
                // switch worked, the reload did not start.
                self.status = if self.status.is_error() {
                    Status::error(format!("{}. {}", result.text(), self.status.text()))
                } else if self.status.is_warning() {
                    result.with_caveat(self.status.text())
                } else {
                    result
                };
                self.profile_loaded = false;
                self.start_profile_operation(ProfileOperation::List);
            }
            (ProfileOperation::AssignApp { .. }, Ok(_))
            | (ProfileOperation::UnassignApp(_), Ok(_)) => {
                self.profile_error = None;
                self.profile_notice = notices.clone();
                if let Some(notices) = notices {
                    self.status = Status::warning(notices);
                }
                self.profile_loaded = false;
                self.start_profile_operation(ProfileOperation::List);
            }
            // The rows shown are from before the failure: they stay, but
            // no change is offered on their word.
            (ProfileOperation::List, Err(error)) => {
                self.profile_changes = ProfileChanges::Unknown;
                self.profile_loaded = true;
                self.profile_error = Some(error.clone());
                self.status = Status::error(error);
            }
            // A refused or failed change may have met a state the last list
            // did not know of: list again. The list clears `profile_error`,
            // so the reason is kept as the notice.
            (_, Err(error)) => {
                self.profile_changes = ProfileChanges::Unknown;
                self.profile_notice = Some(error.clone());
                self.status = Status::error(error);
                self.profile_loaded = false;
                self.start_profile_operation(ProfileOperation::List);
            }
        }
    }
}

/// What a successful `wayexpand profile` run printed: its output, and the
/// warnings and notes it reported on stderr.
pub(crate) struct ProfileOutput {
    pub(crate) stdout: String,
    pub(crate) notices: Vec<String>,
}

/// The `warning:` and `note:` lines of a successful profile command.
fn profile_notices(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .map(str::trim)
        .filter_map(|line| {
            line.strip_prefix("warning: ")
                .or_else(|| line.strip_prefix("note: "))
        })
        .map(|line| {
            let mut line = line.to_owned();
            if let Some(first) = line.get(..1) {
                let upper = first.to_uppercase();
                line.replace_range(..1, &upper);
            }
            line
        })
        .collect()
}

pub(crate) fn wayexpand_cli() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("WAYEXPAND_CLI") {
        return path.into();
    }
    if let Ok(executable) = std::env::current_exe() {
        if let Some(sibling) = executable
            .parent()
            .map(|parent| parent.join("wayexpand"))
            .filter(|candidate| candidate.is_file())
        {
            return sibling;
        }
    }
    "wayexpand".into()
}

/// Whether the GUI offers profile changes (WX-1231G-03). Only a list that
/// loaded and allows them does; each change is still checked by the command
/// that makes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProfileChanges {
    /// No list has loaded yet, the last one failed or could not be read, or
    /// its sources changed while it was made.
    #[default]
    Unknown,
    Allowed,
    /// A change would be refused; the list's notes say why.
    Blocked,
}

/// What `wayexpand profile list --json` reported (schema 1,
/// WX-1231G-06): its profiles, the active one, the assignments, and its
/// notes (interrupted-switch advice and the like). Never parsed from the
/// human output, whose notes may hold any path.
#[derive(Debug, Default)]
pub(crate) struct ProfileListing {
    pub(crate) profiles: Vec<ProfileEntry>,
    pub(crate) active: Option<String>,
    pub(crate) assignments: Vec<AppProfileAssignment>,
    pub(crate) notes: Vec<String>,
    pub(crate) changes: ProfileChanges,
}

pub(crate) fn parse_profile_list(output: &str) -> Result<ProfileListing, String> {
    #[derive(serde::Deserialize)]
    struct Row {
        name: String,
        state: String,
    }
    #[derive(serde::Deserialize)]
    struct Assignment {
        app_id: String,
        profile: String,
    }
    #[derive(serde::Deserialize)]
    struct Listing {
        schema: u32,
        active: Option<String>,
        #[serde(default)]
        profiles: Vec<Row>,
        #[serde(default)]
        assignments: Vec<Assignment>,
        #[serde(default)]
        notes: Vec<String>,
        #[serde(default)]
        owned: Option<bool>,
        #[serde(default)]
        interrupted_switch: bool,
        #[serde(default)]
        changes: Option<String>,
    }
    let unreadable = || {
        "The profile list from `wayexpand` could not be read; the GUI and the `wayexpand` command may be from different releases".to_owned()
    };
    let listing: Listing = serde_json::from_str(output.trim()).map_err(|_| unreadable())?;
    if listing.schema != 1 {
        return Err(unreadable());
    }
    // An older `wayexpand` without `changes` does not say whether a change
    // settles its interrupted switch or is refused, so one blocks, as does
    // another library's directory and a value this GUI does not know.
    let changes = match listing.changes.as_deref() {
        Some("ready" | "settles_first") => ProfileChanges::Allowed,
        Some("unknown") => ProfileChanges::Unknown,
        Some(_) => ProfileChanges::Blocked,
        None if listing.owned == Some(false) || listing.interrupted_switch => {
            ProfileChanges::Blocked
        }
        None => ProfileChanges::Allowed,
    };
    Ok(ProfileListing {
        changes,
        profiles: listing
            .profiles
            .into_iter()
            .map(|row| ProfileEntry {
                valid: row.state == "valid",
                name: row.name,
            })
            .collect(),
        active: listing.active,
        assignments: listing
            .assignments
            .into_iter()
            .map(|assignment| AppProfileAssignment {
                app_id: assignment.app_id,
                profile: assignment.profile,
            })
            .collect(),
        notes: listing.notes,
    })
}

#[cfg(test)]
mod tests {
    use super::{parse_profile_list, profile_notices, ProfileChanges, ProfileOutput};
    use crate::{GuiApp, ProfileOperation};

    fn profile_test_app(name: &str) -> (GuiApp, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "wayexpand-gui-profile-{name}-{}.toml",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        (GuiApp::load(path.clone()).unwrap(), path)
    }

    /// WX-1231G-03: a list saying no change would go ahead blocks every
    /// profile change until a later list clears it; a pending record the
    /// next change settles on its own does not. An older `wayexpand`
    /// without `changes` blocks for another library's directory or any
    /// interrupted switch, and a value this GUI does not know blocks.
    #[test]
    fn a_list_that_blocks_changes_disables_them() {
        let listing = |extra: &str| {
            format!(
                r#"{{"schema":1,"config":"/x.toml","interrupted_switch":true,"active":"home","profiles":[{{"name":"home","active":true,"state":"valid","detail":null}},{{"name":"work","active":false,"state":"valid","detail":null}}],"assignments":[],"notes":["recover"]{extra}}}"#
            )
        };
        use ProfileChanges::{Allowed, Blocked, Unknown};
        for (extra, changes) in [
            (r#","owned":true,"changes":"ready""#, Allowed),
            (r#","owned":true,"changes":"settles_first""#, Allowed),
            (r#","owned":true,"changes":"recover_required""#, Blocked),
            (r#","owned":false,"changes":"not_owner""#, Blocked),
            (r#","owned":true,"changes":"something-new""#, Blocked),
            (r#","owned":true,"changes":"unknown""#, Unknown),
            (r#","owned":true"#, Blocked),
            (r#","owned":false"#, Blocked),
        ] {
            assert_eq!(
                parse_profile_list(&listing(extra)).unwrap().changes,
                changes,
                "{extra}"
            );
        }
        let quiet = |extra: &str| {
            parse_profile_list(&format!(r#"{{"schema":1,"active":null{extra}}}"#))
                .unwrap()
                .changes
        };
        assert_eq!(quiet(""), Allowed);
        assert_eq!(quiet(r#","owned":false"#), Blocked);
        let (mut app, path) = profile_test_app("changes-blocked");
        app.finish_profile_operation(
            ProfileOperation::List,
            Ok(ProfileOutput {
                stdout: listing(r#","owned":true,"changes":"recover_required""#),
                notices: Vec::new(),
            }),
        );
        assert_eq!(app.profile_changes, Blocked);
        app.start_profile_operation(ProfileOperation::Switch("work".to_owned()));
        assert!(app.profile_receiver.is_none(), "a blocked switch started");
        assert!(app.status.is_warning());
        app.finish_profile_operation(
            ProfileOperation::List,
            Ok(ProfileOutput {
                stdout: listing(r#","owned":true,"changes":"ready""#),
                notices: Vec::new(),
            }),
        );
        assert_eq!(app.profile_changes, Allowed);
        let _ = std::fs::remove_file(path);
    }

    /// WX-1231G-03: a list that fails or cannot be read withdraws what an
    /// earlier one allowed. Its rows stay, no change starts, and a list
    /// still can; the next good list allows changes again. Before any list
    /// nothing is offered either.
    #[test]
    fn a_list_that_fails_withdraws_profile_changes() {
        let (mut app, path) = profile_test_app("list-fails");
        let good = || {
            Ok(ProfileOutput {
                stdout: r#"{"schema":1,"changes":"ready","active":"home","profiles":[{"name":"home","state":"valid"},{"name":"work","state":"valid"}],"assignments":[{"app_id":"org.example.App","profile":"work"}]}"#.into(),
                notices: Vec::new(),
            })
        };
        let output = |text: &str| {
            Ok(ProfileOutput {
                stdout: text.into(),
                notices: Vec::new(),
            })
        };
        let changes = || {
            [
                ProfileOperation::Switch("work".into()),
                ProfileOperation::Create("new".into()),
                ProfileOperation::AssignApp {
                    app_id: "org.example.App".into(),
                    profile: "work".into(),
                },
                ProfileOperation::UnassignApp("org.example.App".into()),
            ]
        };
        assert_eq!(app.profile_changes, ProfileChanges::Unknown);
        for failure in [
            || Err("Could not start `wayexpand profile`: not found".to_owned()),
            || Err("Profile worker stopped unexpectedly".to_owned()),
            || Err("the switch record could not be read".to_owned()),
        ]
        .map(|failure: fn() -> Result<ProfileOutput, String>| failure())
        .into_iter()
        .chain([output("not json"), output(r#"{"schema":2,"active":null}"#)])
        {
            app.finish_profile_operation(ProfileOperation::List, good());
            assert_eq!(app.profile_changes, ProfileChanges::Allowed);
            app.finish_profile_operation(ProfileOperation::List, failure);
            assert_eq!(app.profile_changes, ProfileChanges::Unknown);
            assert!(app.profile_error.is_some());
            assert_eq!(app.profiles.len(), 2, "the rows stay");
            for change in changes() {
                app.start_profile_operation(change);
                assert!(app.profile_receiver.is_none(), "a change started");
                assert!(app.status.is_warning());
            }
        }
        // A new list can still be asked for.
        app.start_profile_operation(ProfileOperation::List);
        assert!(app.profile_receiver.take().is_some());
        // A change that failed lists again and keeps its reason after it.
        app.finish_profile_operation(ProfileOperation::List, good());
        app.finish_profile_operation(
            ProfileOperation::Switch("work".into()),
            Err("the profile belongs to another library".into()),
        );
        assert_eq!(app.profile_changes, ProfileChanges::Unknown);
        assert!(app.profile_receiver.take().is_some(), "no new list");
        app.finish_profile_operation(ProfileOperation::List, good());
        assert_eq!(app.profile_changes, ProfileChanges::Allowed);
        assert_eq!(
            app.profile_notice.as_deref(),
            Some("the profile belongs to another library")
        );
        let _ = std::fs::remove_file(path);
    }

    /// A switch's result never hides a reload that could not be requested:
    /// the switch worked, but the GUI did not reload the library.
    #[test]
    fn a_switch_keeps_a_reload_that_could_not_start_visible() {
        let (mut app, path) = profile_test_app("reload-error");
        app.runtime_sender = None;
        app.runtime_unavailable = false;
        app.pending_reload_revision = None;
        app.finish_profile_operation(
            ProfileOperation::Switch("work".into()),
            Ok(ProfileOutput {
                stdout: String::new(),
                notices: Vec::new(),
            }),
        );
        app.profile_receiver = None;
        assert!(app.status.is_error(), "{}", app.status.text());
        assert!(app.status.text().starts_with("Active profile: work. "));
        // An older status, with a reload already pending, is never taken
        // for this switch's reload outcome.
        app.status = crate::Status::error("an earlier save failed".to_owned());
        app.pending_reload_revision = Some(app.config_revision.clone());
        app.finish_profile_operation(
            ProfileOperation::Switch("home".into()),
            Ok(ProfileOutput {
                stdout: String::new(),
                notices: Vec::new(),
            }),
        );
        app.profile_receiver = None;
        assert!(app.status.is_success(), "{}", app.status.text());
        assert_eq!(app.status.text(), "Active profile: home");
        let _ = std::fs::remove_file(path);
    }

    /// WX-1230F-05: a switch's warning outlasts the reload status that
    /// follows it and the list refresh; the next clean result clears it.
    /// Interrupted-switch advice from the list stays until a list no
    /// longer reports it, whatever other results arrive.
    #[test]
    fn profile_warnings_survive_the_reload_and_list_refresh() {
        let (mut app, path) = profile_test_app("notice");
        let warning =
            "warning: profile is active, but the daemon did not confirm a reload: refused";
        app.finish_profile_operation(
            ProfileOperation::Switch("work".into()),
            Ok(ProfileOutput {
                stdout: String::new(),
                notices: profile_notices(warning),
            }),
        );
        app.profile_receiver = None;
        // A later status (a failed reload) does not remove the notice.
        app.status = crate::Status::error("reload failed".to_owned());
        app.finish_profile_operation(
            ProfileOperation::List,
            Ok(ProfileOutput {
                stdout: r#"{"schema":1,"active":"work","profiles":[{"name":"home","state":"valid"},{"name":"work","state":"valid"}],"assignments":[],"notes":["a switch of /x from profile home to profile work was interrupted"]}"#.into(),
                notices: Vec::new(),
            }),
        );
        assert!(app
            .profile_notice
            .as_deref()
            .is_some_and(|notice| notice.contains("did not confirm a reload")));
        assert!(app
            .profile_recovery
            .as_deref()
            .is_some_and(|note| note.contains("was interrupted")));
        // The first row keeps its prefix: both profiles are listed.
        assert_eq!(app.profiles.len(), 2);
        assert_eq!(app.profiles[0].name, "home");
        assert_eq!(app.active_profile.as_deref(), Some("work"));

        // A clean assignment replaces the notice; the advice remains.
        app.finish_profile_operation(
            ProfileOperation::UnassignApp("org.example.App".into()),
            Ok(ProfileOutput {
                stdout: String::new(),
                notices: Vec::new(),
            }),
        );
        app.profile_receiver = None;
        assert!(app.profile_notice.is_none());
        assert!(app.profile_recovery.is_some());
        // A list without the advice clears it.
        app.finish_profile_operation(
            ProfileOperation::List,
            Ok(ProfileOutput {
                stdout: r#"{"schema":1,"active":"work","profiles":[{"name":"work","state":"valid"}],"notes":[]}"#.into(),
                notices: Vec::new(),
            }),
        );
        assert!(app.profile_recovery.is_none());
        let _ = std::fs::remove_file(path);
    }

    /// WX-1230E-09: a saved change that reports a problem on stderr shows
    /// it; other stderr text is not surfaced as a notice.
    #[test]
    fn warnings_of_a_successful_profile_command_are_kept() {
        let notices = profile_notices(
            "warning: profile is active, but the daemon did not confirm a reload: refused\nnote: finished an interrupted switch to profile work\ntrace noise\n",
        );
        assert_eq!(
            notices,
            [
                "Profile is active, but the daemon did not confirm a reload: refused",
                "Finished an interrupted switch to profile work",
            ]
        );
        assert!(profile_notices("").is_empty());
    }

    /// WX-1231G-06: the list is read from its JSON, so a note holding any
    /// text (a path with an arrow, row-like lines) never becomes a row or
    /// an assignment; another schema or plain text is refused.
    #[test]
    fn the_profile_list_is_read_from_its_json_only() {
        let listing = parse_profile_list(
            r#"{"schema":1,"config":"/a -> b/x.toml","owned":true,"interrupted_switch":true,"active":"personal","profiles":[{"name":"personal","active":true,"state":"valid","detail":null},{"name":"broken","active":false,"state":"invalid","detail":"conflicts"}],"assignments":[{"app_id":"org.kde.konsole","profile":"personal"}],"notes":["run `wayexpand profile recover <name> '/a -> b/x.toml'`\n  fake [valid]\n  evil -> broken"]}"#,
        )
        .unwrap();
        assert_eq!(listing.active.as_deref(), Some("personal"));
        assert_eq!(listing.profiles.len(), 2);
        assert!(listing.profiles[0].valid && !listing.profiles[1].valid);
        assert_eq!(listing.assignments.len(), 1);
        assert_eq!(listing.assignments[0].app_id, "org.kde.konsole");
        assert_eq!(listing.notes.len(), 1);
        for output in [
            "* personal [valid]\n  org.kde.konsole -> work\n",
            r#"{"schema":2,"active":null}"#,
            "",
        ] {
            assert!(parse_profile_list(output).is_err(), "{output}");
        }
    }

    /// WX-1231G-06: no profile change starts while a save is running, and
    /// a reload asked for while another is pending runs once that one is
    /// done, its snapshot (which may predate the change) not applied.
    #[test]
    fn a_profile_change_waits_for_saves_and_reloads_follow_it() {
        let (mut app, path) = profile_test_app("sequencing");
        let save = || crate::PendingSave {
            request_id: 0,
            candidate: app.config.clone(),
            base: app.config.clone(),
            base_document: app.config_document.clone(),
            preview_revision: 0,
            intent: crate::SaveIntent::Settings,
            setting_mutation: None,
            attempts: 0,
        };
        let pending = save();
        app.queued_save = Some(pending);
        app.profile_changes = ProfileChanges::Allowed;
        app.start_profile_operation(ProfileOperation::Switch("work".into()));
        assert!(app.profile_receiver.is_none());
        assert!(app.status.is_warning(), "{}", app.status.text());
        app.queued_save = None;
        // A reload already pending: the new request is remembered.
        app.pending_reload_revision = Some(app.config_revision.clone());
        app.perform_reload();
        assert!(app.reload_again);
        let _ = std::fs::remove_file(path);
    }
}
