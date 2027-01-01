//! WX-1230E-03 / WX-1230F-02: a `profile switch` process killed at each
//! step (abort: no destructor, no rollback) never leads a later profile
//! command to checkpoint one profile's library over another's.
//!
//! Debug builds only: release builds compile the crash hook out, and CI
//! also runs the tests in release mode.
#![cfg(debug_assertions)]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn private_file(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn snippet(trigger: &str) -> String {
    format!("[[expansion]]\ntrigger = \"{trigger}\"\nreplacement = \"x\"\n")
}

/// A private home with profiles `home` (active, edited since its
/// checkpoint) and `work`, and a runner for `wayexpand` inside it.
struct Home {
    home: std::path::PathBuf,
    primary: std::path::PathBuf,
    profiles: std::path::PathBuf,
}

impl Home {
    fn new(label: &str) -> Self {
        let home = std::env::temp_dir().join(format!(
            "wayexpand-profile-crash-{}-{label}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let library = home.join("wayexpand");
        let profiles = library.join("profiles");
        private_dir(&home);
        private_dir(&library);
        private_dir(&profiles);
        let primary = library.join("expansions.toml");
        private_file(&primary, &snippet(";home-live"));
        private_file(&profiles.join("home.toml"), &snippet(";home-old"));
        private_file(&profiles.join("work.toml"), &snippet(";work"));
        private_file(&profiles.join("active"), "home");
        Self {
            home,
            primary,
            profiles,
        }
    }

    fn run(&self, args: &[&str], crash: Option<&str>) -> std::process::Output {
        self.run_with(args, crash, None)
    }

    fn run_with(
        &self,
        args: &[&str],
        crash: Option<&str>,
        storage_fault: Option<&str>,
    ) -> std::process::Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wayexpand"));
        command.env_remove("WAYEXPAND_TEST_STORAGE_FAULT");
        if let Some(fault) = storage_fault {
            command.env("WAYEXPAND_TEST_STORAGE_FAULT", fault);
        }
        command
            .args(args)
            .arg(&self.primary)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join("config"))
            .env("XDG_DATA_HOME", self.home.join("data"))
            .env("XDG_STATE_HOME", self.home.join("state"))
            .env("XDG_RUNTIME_DIR", self.home.join("runtime"))
            .env_remove("WAYEXPAND_SOCKET")
            .env_remove("WAYEXPAND_TEST_PROFILE_CRASH");
        if let Some(point) = crash {
            command.env("WAYEXPAND_TEST_PROFILE_CRASH", point);
        }
        command.output().unwrap()
    }

    /// `profile switch work` killed at `point`, witnessed: it died of
    /// SIGABRT (the crash hook), not of a parse or setup failure.
    fn crash_switch_to_work(&self, point: &str) {
        use std::os::unix::process::ExitStatusExt;
        let crashed = self.run(&["profile", "switch", "work"], Some(point));
        assert_eq!(
            crashed.status.signal(),
            Some(libc_sigabrt()),
            "{point}: the switch was not killed at its crash point: {:?} {}",
            crashed.status,
            String::from_utf8_lossy(&crashed.stderr)
        );
    }

    /// The one trigger a library file holds.
    fn trigger(&self, path: &Path) -> String {
        let text = fs::read_to_string(path).unwrap();
        let triggers: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix("trigger = \""))
            .filter_map(|rest| rest.strip_suffix('"'))
            .collect();
        assert_eq!(triggers.len(), 1, "{}: {text}", path.display());
        triggers[0].to_owned()
    }

    fn active(&self) -> Option<String> {
        wayexpand_core::read_profile_marker(&self.profiles.join("active"))
            .unwrap()
            .and_then(|marker| marker.profile)
    }

    fn journal_exists(&self) -> bool {
        self.profiles.join("switch-journal").exists()
    }

    /// Leftovers of an interrupted write: temporary files in the library
    /// or profiles directory. The crash may leave one (abort runs no
    /// cleanup); a completed later command must not add any.
    fn temporaries(&self) -> Vec<String> {
        let mut found = Vec::new();
        for directory in [self.primary.parent().unwrap(), self.profiles.as_path()] {
            for entry in fs::read_dir(directory).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let expected = matches!(
                    name.as_str(),
                    "expansions.toml"
                        | "profiles"
                        | "active"
                        | "switch-journal"
                        | ".checkpoint-base"
                ) || name.ends_with(".lock")
                    || (name.ends_with(".toml") && !name.starts_with('.'));
                if !expected {
                    found.push(name);
                }
            }
        }
        found.sort();
        found
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

fn libc_sigabrt() -> i32 {
    6
}

/// Every crash point is unambiguous here (the library is not edited
/// after the crash), so the next profile change, a fresh process, must
/// succeed: it finishes or undoes the interrupted switch, then switches
/// back to `home`. Both libraries are kept exactly, the marker names
/// `home`, the switch record is gone, and no temporary file is added.
#[test]
fn a_switch_killed_at_any_step_never_overwrites_a_profile() {
    for point in [
        "after-checkpoint",
        "after-journal",
        "activation-refused",
        "activation-uncertain",
        "after-primary",
        "after-marker",
    ] {
        let home = Home::new(point);
        home.crash_switch_to_work(point);
        let left_by_crash = home.temporaries();
        let next = home.run(&["profile", "switch", "home"], None);
        assert!(
            next.status.success(),
            "{point}: the next switch did not settle the interrupted one: {}",
            String::from_utf8_lossy(&next.stderr)
        );
        assert_eq!(
            home.trigger(&home.profiles.join("work.toml")),
            ";work",
            "{point}"
        );
        assert_eq!(home.trigger(&home.primary), ";home-live", "{point}");
        assert_eq!(
            home.trigger(&home.profiles.join("home.toml")),
            ";home-live",
            "{point}: home's edits were not checkpointed"
        );
        assert_eq!(home.active().as_deref(), Some("home"), "{point}");
        assert!(!home.journal_exists(), "{point}: the switch record remains");
        let after = home.temporaries();
        assert!(
            after.iter().all(|name| left_by_crash.contains(name)),
            "{point}: temporary files added: {after:?} (the crash left {left_by_crash:?})"
        );
        // Settling is idempotent: another command finds nothing to do.
        let again = home.run(&["profile", "switch", "home"], None);
        assert!(again.status.success(), "{point}");
        assert!(
            String::from_utf8_lossy(&again.stdout).contains("already active"),
            "{point}"
        );
    }
}

/// Ambiguous: the library was replaced by the interrupted switch and then
/// edited, so whose edits they are cannot be told. The next change must
/// refuse, changing nothing: the switch record, the edited library and
/// both profiles stay exactly as they were, across repeated attempts.
#[test]
fn an_ambiguous_interrupted_switch_keeps_every_copy() {
    for point in ["activation-uncertain", "after-primary"] {
        let home = Home::new(point);
        home.crash_switch_to_work(point);
        assert!(home.journal_exists(), "{point}");
        private_file(&home.primary, &snippet(";edited-after-crash"));
        let snapshot = |home: &Home| {
            [
                fs::read(&home.primary).unwrap(),
                fs::read(home.profiles.join("home.toml")).unwrap(),
                fs::read(home.profiles.join("work.toml")).unwrap(),
                fs::read(home.profiles.join("switch-journal")).unwrap(),
                fs::read(home.profiles.join("active")).unwrap(),
            ]
        };
        let before = snapshot(&home);
        for attempt in 0..2 {
            let next = home.run(&["profile", "switch", "home"], None);
            assert!(!next.status.success(), "{point} #{attempt}");
            let stderr = String::from_utf8_lossy(&next.stderr);
            assert!(
                stderr.contains("has been edited since") && stderr.contains("profile recover"),
                "{point} #{attempt}: {stderr}"
            );
            assert_eq!(snapshot(&home), before, "{point} #{attempt}");
        }
        assert_eq!(home.trigger(&home.profiles.join("work.toml")), ";work");
        // The user's word settles it, keeping the edited library.
        let recover = home.run(&["profile", "recover", "work"], None);
        assert!(
            recover.status.success(),
            "{point}: {}",
            String::from_utf8_lossy(&recover.stderr)
        );
        assert!(!home.journal_exists(), "{point}");
        assert_eq!(home.active().as_deref(), Some("work"), "{point}");
        assert_eq!(home.trigger(&home.primary), ";edited-after-crash");
    }
}

/// WX-1231G-03: `profile list --json` says whether a profile change would
/// go ahead, without acting: `settles_first` for a pending record the next
/// change finishes on its own, `recover_required` once the library was
/// edited since, `ready` after recovery. Listing changes nothing.
#[test]
fn list_reports_whether_a_change_would_go_ahead() {
    let home = Home::new("list-changes");
    let changes = |home: &Home| {
        let listed = home.run(&["profile", "list", "--json"], None);
        assert!(listed.status.success());
        let json: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
        (
            json["changes"].as_str().unwrap().to_owned(),
            json["interrupted_switch"].as_bool().unwrap(),
            json["notes"].to_string(),
        )
    };
    assert_eq!(changes(&home).0, "ready");
    home.crash_switch_to_work("after-primary");
    let journal = fs::read(home.profiles.join("switch-journal")).unwrap();
    let (verdict, interrupted, notes) = changes(&home);
    assert_eq!((verdict.as_str(), interrupted), ("settles_first", true));
    assert!(notes.contains("finishes or undoes it"), "{notes}");
    assert_eq!(
        fs::read(home.profiles.join("switch-journal")).unwrap(),
        journal
    );
    private_file(&home.primary, &snippet(";edited-after-crash"));
    let (verdict, interrupted, notes) = changes(&home);
    assert_eq!((verdict.as_str(), interrupted), ("recover_required", true));
    assert!(notes.contains("every profile change refuses"), "{notes}");
    // The verdict matches what a change does.
    assert!(!home
        .run(&["profile", "switch", "home"], None)
        .status
        .success());
    assert!(home
        .run(&["profile", "recover", "work"], None)
        .status
        .success());
    assert_eq!(changes(&home), ("ready".to_owned(), false, "[]".to_owned()));
}

/// WX-1231G-03: whatever `list` reads, a change to it while the profiles
/// are judged makes every state `unknown`, in the text as in the JSON, and
/// says no profile change is known to go ahead. A quiet listing keeps its
/// states, and listing never writes.
#[test]
fn a_list_judged_across_a_change_is_unknown() {
    let list = |home: &Home, json: bool, edit: Option<&Path>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wayexpand"));
        command.args(["profile", "list"]);
        if json {
            command.arg("--json");
        }
        command
            .arg(&home.primary)
            .env("HOME", &home.home)
            .env("XDG_CONFIG_HOME", home.home.join("config"))
            .env("XDG_DATA_HOME", home.home.join("data"))
            .env("XDG_STATE_HOME", home.home.join("state"))
            .env("XDG_RUNTIME_DIR", home.home.join("runtime"))
            .env_remove("WAYEXPAND_SOCKET")
            .env_remove("WAYEXPAND_TEST_PROFILE_LIST_EDIT");
        if let Some(path) = edit {
            command.env("WAYEXPAND_TEST_PROFILE_LIST_EDIT", path);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    // The standard library, and one elsewhere, which is served without the
    // standard layers but still with the `snippets.d` beside it.
    for (place, standard) in [("standard", true), ("elsewhere", false)] {
        for source in ["library", "layer", "assignments", "marker", "profile"] {
            for json in [true, false] {
                let label = format!("{place}/{source}/json={json}");
                let mut home = Home::new("list-across-change");
                if standard {
                    private_dir(&home.home.join("config"));
                    let library = home.home.join("config/wayexpand");
                    fs::rename(home.primary.parent().unwrap(), &library).unwrap();
                    home.primary = library.join("expansions.toml");
                    home.profiles = library.join("profiles");
                }
                let layers = home.primary.parent().unwrap().join("snippets.d");
                private_dir(&layers);
                let quiet = list(&home, json, None);
                assert!(quiet.contains("valid"), "{label}: {quiet}");
                assert!(!quiet.contains("unknown"), "{label}: {quiet}");
                let edited = match source {
                    "library" => home.primary.clone(),
                    "layer" => layers.join("new.toml"),
                    "assignments" => home.profiles.join("applications.toml"),
                    "marker" => home.profiles.join("active"),
                    _ => home.profiles.join("work.toml"),
                };
                let untouched: Vec<_> = [
                    home.primary.clone(),
                    home.profiles.join("home.toml"),
                    home.profiles.join("work.toml"),
                    home.profiles.join("active"),
                ]
                .into_iter()
                .filter(|path| *path != edited)
                .map(|path| (fs::read(&path).unwrap(), path))
                .collect();
                let output = list(&home, json, Some(&edited));
                assert!(
                    output.contains("changed while they were read"),
                    "{label}: {output}"
                );
                if json {
                    let output: serde_json::Value = serde_json::from_str(&output).unwrap();
                    assert_eq!(output["changes"], "unknown", "{label}");
                    let rows = output["profiles"].as_array().unwrap();
                    assert_eq!(rows.len(), 2, "{label}");
                    assert!(
                        rows.iter().all(|row| row["state"] == "unknown"),
                        "{label}: {output}"
                    );
                } else {
                    assert_eq!(
                        output.matches(" [unknown: ").count(),
                        2,
                        "{label}: {output}"
                    );
                    assert!(
                        !output.contains("[valid]") && !output.contains("[invalid"),
                        "{label}: {output}"
                    );
                }
                for (bytes, path) in untouched {
                    assert_eq!(fs::read(&path).unwrap(), bytes, "{label}");
                }
            }
        }
    }
}

/// WX-1231G-02: the real commit path (core's conditional replacement)
/// failing in each way a switch must tell apart, then a fresh process
/// settling it. Nothing replaced: the record goes and `home` stays.
/// Rolled back (an outside edit won): nothing activated, the edit kept as
/// the library. Committed but unsynced, or a failed rollback: the record
/// stays, the next switch finishes it, and a displaced edit survives as a
/// conflict file.
#[test]
fn a_switch_whose_commit_fails_is_told_apart_and_settled() {
    const EDIT: &[u8] = b"\n# outside edit\n";
    let conflict_files = |home: &Home| -> Vec<Vec<u8>> {
        fs::read_dir(home.primary.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().is_file() && entry.path() != home.primary)
            .filter_map(|entry| fs::read(entry.path()).ok())
            .filter(|bytes| bytes.ends_with(EDIT))
            .collect()
    };
    for fault in [
        "exchange-fails",
        "edit-then-rollback",
        "sync-after-commit",
        "edit-then-rollback-fails",
    ] {
        let home = Home::new(fault);
        // A round trip first, so both libraries carry snippet IDs and the
        // fault meets the switch's own save, not an ID migration's.
        for name in ["work", "home"] {
            assert!(home
                .run(&["profile", "switch", name], None)
                .status
                .success());
        }
        // An edit in the live copy only, so a stale copy of `home` is told
        // from this one; every later comparison is of whole files.
        private_file(&home.primary, &snippet(";home-live"));
        assert!(home
            .run(&["profile", "switch", "work"], None)
            .status
            .success());
        let work_live = fs::read(&home.primary).unwrap();
        assert!(home
            .run(&["profile", "switch", "home"], None)
            .status
            .success());
        let home_live = fs::read(&home.primary).unwrap();
        let work_saved = fs::read(home.profiles.join("work.toml")).unwrap();
        let edited = [home_live.as_slice(), EDIT].concat();
        let temporaries = home.temporaries();
        let switched = home.run_with(&["profile", "switch", "work"], None, Some(fault));
        let stderr = String::from_utf8_lossy(&switched.stderr).into_owned();
        assert!(!switched.status.success(), "{fault}: {stderr}");
        assert_eq!(
            fs::read(home.profiles.join("work.toml")).unwrap(),
            work_saved,
            "{fault}"
        );
        assert_eq!(home.active().as_deref(), Some("home"), "{fault}");
        let library = fs::read(&home.primary).unwrap();
        match fault {
            "exchange-fails" => {
                assert!(!home.journal_exists(), "{fault}: {stderr}");
                assert_eq!(library, home_live, "{fault}");
            }
            "edit-then-rollback" => {
                assert!(
                    stderr.contains("nothing was activated"),
                    "{fault}: {stderr}"
                );
                assert!(!home.journal_exists(), "{fault}");
                assert_eq!(library, edited, "{fault}");
            }
            _ => {
                assert!(
                    stderr.contains("may already hold profile work"),
                    "{fault}: {stderr}"
                );
                assert!(home.journal_exists(), "{fault}");
                assert_eq!(library, work_live, "{fault}");
            }
        }
        let kept_before = conflict_files(&home);
        if fault == "edit-then-rollback-fails" {
            assert_eq!(
                kept_before,
                std::slice::from_ref(&edited),
                "{fault}: the displaced edit was lost"
            );
        } else {
            assert!(kept_before.is_empty(), "{fault}");
        }
        // A fresh process settles whatever was left, without the fault.
        let next = home.run(&["profile", "switch", "home"], None);
        assert!(
            next.status.success(),
            "{fault}: {}",
            String::from_utf8_lossy(&next.stderr)
        );
        assert!(!home.journal_exists(), "{fault}");
        assert_eq!(home.active().as_deref(), Some("home"), "{fault}");
        assert_eq!(
            home.trigger(&home.profiles.join("work.toml")),
            ";work",
            "{fault}"
        );
        let settled = if fault == "edit-then-rollback" {
            &edited
        } else {
            &home_live
        };
        assert_eq!(&fs::read(&home.primary).unwrap(), settled, "{fault}");
        assert_eq!(conflict_files(&home), kept_before, "{fault}");
        // Settling is idempotent and leaves no staging file behind.
        let again = home.run(&["profile", "switch", "home"], None);
        assert!(
            again.status.success(),
            "{fault}: {}",
            String::from_utf8_lossy(&again.stderr)
        );
        assert_eq!(&fs::read(&home.primary).unwrap(), settled, "{fault}");
        assert_eq!(conflict_files(&home), kept_before, "{fault}");
        // (The kept conflict file is compared above.)
        let mut left = home.temporaries();
        left.retain(|name| !name.contains(".conflict-"));
        assert_eq!(left, temporaries, "{fault}");
    }
    // A fault the hook does not know fails the save instead of passing for
    // an ordinary one.
    let home = Home::new("unknown-fault");
    let refused = home.run_with(&["profile", "switch", "work"], None, Some("no-such-fault"));
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("unknown WAYEXPAND_TEST_STORAGE"));
    assert_eq!(home.trigger(&home.primary), ";home-live");
}
