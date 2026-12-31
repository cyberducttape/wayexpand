use crate::*;

impl GuiApp {
    pub(crate) fn start_profile_operation(&mut self, operation: ProfileOperation) {
        if self.profile_receiver.is_some() {
            return;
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
                        command.arg("list");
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
                        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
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
        // WX-1230E-09: a change can be saved and still report a problem
        // (a reload the daemon did not confirm, an interrupted switch it
        // settled); show it instead of a plain success.
        let notices = match &result {
            Ok(output) if !output.notices.is_empty() => Some(output.notices.join(" ")),
            _ => None,
        };
        match (operation, result) {
            (ProfileOperation::List, Ok(output)) => {
                let (profiles, active, assignments) = parse_profile_list(&output.stdout);
                self.profiles = profiles;
                self.active_profile = active;
                self.profile_app_assignments = assignments;
                if self.profile_app_target.is_none() {
                    self.profile_app_target = self.profiles.first().map(|entry| entry.name.clone());
                }
                self.profile_loaded = true;
                self.profile_error = None;
            }
            (ProfileOperation::Switch(name), Ok(_)) | (ProfileOperation::Create(name), Ok(_)) => {
                self.active_profile = Some(name.clone());
                self.profile_error = None;
                self.status = match &notices {
                    Some(notices) => Status::warning(format!("Active profile: {name}. {notices}")),
                    None => Status::success(format!("Active profile: {name}")),
                };
                self.perform_reload();
                self.profile_loaded = false;
                self.start_profile_operation(ProfileOperation::List);
            }
            (ProfileOperation::AssignApp { .. }, Ok(_))
            | (ProfileOperation::UnassignApp(_), Ok(_)) => {
                self.profile_error = None;
                if let Some(notices) = notices {
                    self.status = Status::warning(notices);
                }
                self.profile_loaded = false;
                self.start_profile_operation(ProfileOperation::List);
            }
            (operation, Err(error)) => {
                if matches!(operation, ProfileOperation::List) {
                    self.profile_loaded = true;
                }
                self.profile_error = Some(error.clone());
                self.status = Status::error(error);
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

fn parse_profile_list(
    output: &str,
) -> (Vec<ProfileEntry>, Option<String>, Vec<AppProfileAssignment>) {
    let mut profiles = Vec::new();
    let mut active_profile = None;
    let mut assignments = Vec::new();
    for line in output.lines() {
        if let Some((app_id, profile)) = line.trim().split_once(" -> ") {
            if !app_id.is_empty() && !profile.is_empty() {
                assignments.push(AppProfileAssignment {
                    app_id: app_id.to_owned(),
                    profile: profile.to_owned(),
                });
            }
            continue;
        }
        let (active, entry) = if let Some(entry) = line.strip_prefix("* ") {
            (true, entry)
        } else if let Some(entry) = line.strip_prefix("  ") {
            (false, entry)
        } else {
            continue;
        };
        let Some((name, state)) = entry.rsplit_once(" [") else {
            continue;
        };
        let Some(state) = state.strip_suffix(']') else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        if active {
            active_profile = Some(name.to_owned());
        }
        profiles.push(ProfileEntry {
            name: name.to_owned(),
            valid: state == "valid",
        });
    }
    (profiles, active_profile, assignments)
}

#[cfg(test)]
mod tests {
    use super::{parse_profile_list, profile_notices};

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

    #[test]
    fn parses_cli_profile_rows_and_keeps_invalid_entries_disabled() {
        let (profiles, active, assignments) = parse_profile_list(
            "* personal [valid]\n  work [valid]\n  broken [invalid]\n  org.kde.konsole -> work\nNo profiles yet",
        );
        assert_eq!(active.as_deref(), Some("personal"));
        assert_eq!(profiles.len(), 3);
        assert!(profiles[0].valid && profiles[1].valid);
        assert!(!profiles[2].valid);
        assert_eq!(profiles[2].name, "broken");
        assert_eq!(assignments.len(), 1);
        assert_eq!(assignments[0].app_id, "org.kde.konsole");
        assert_eq!(assignments[0].profile, "work");
    }
}
