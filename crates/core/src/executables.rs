//! Finding WayExpand's own executables (`wayexpand`, `wayexpand-ibus`,
//! `wayexpand-gui`, ...).
//!
//! PATH alone is not enough: the per-user installers put the programs in
//! `~/.local/bin`, which a graphical session (and so the GUI and every
//! process it starts) need not have on PATH. Every front end and setup step
//! therefore looks in the same places, in the same order:
//!
//! 1. the directory of the running executable, so a program finds the
//!    helpers of its own build first and never mixes two installations;
//! 2. the active per-user installation, `~/.local/lib/wayexpand/current/bin`;
//! 3. the system installation directories, `/usr/bin` and `/usr/local/bin`;
//! 4. PATH.

use std::{
    env,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

/// The directory of the active per-user installation's programs.
pub fn user_installation_bin_dir() -> Option<PathBuf> {
    let home = env::var_os("HOME").filter(|home| !home.is_empty())?;
    Some(PathBuf::from(home).join(".local/lib/wayexpand/current/bin"))
}

/// The system directories packages install WayExpand's programs into.
pub const SYSTEM_BIN_DIRS: [&str; 2] = ["/usr/bin", "/usr/local/bin"];

/// Every executable file named `name` in the search order above, without
/// duplicates (two paths to one file count once).
pub fn wayexpand_executable_candidates(name: &str) -> Vec<PathBuf> {
    let current_dir = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let path = env::var_os("PATH");
    candidates_in(
        name,
        current_dir.as_deref(),
        user_installation_bin_dir().as_deref(),
        path.as_deref(),
    )
}

/// The first executable file named `name` in the search order above.
pub fn find_wayexpand_executable(name: &str) -> Option<PathBuf> {
    wayexpand_executable_candidates(name).into_iter().next()
}

/// Whether `path` lies in a system program directory, where a launcher
/// started without the user's shell profile still finds it by name.
pub fn in_system_bin_dir(path: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| SYSTEM_BIN_DIRS.iter().any(|dir| parent == Path::new(dir)))
}

fn candidates_in(
    name: &str,
    current_dir: Option<&Path>,
    user_dir: Option<&Path>,
    path: Option<&std::ffi::OsStr>,
) -> Vec<PathBuf> {
    let mut directories: Vec<PathBuf> = Vec::new();
    directories.extend(current_dir.map(Path::to_path_buf));
    directories.extend(user_dir.map(Path::to_path_buf));
    directories.extend(SYSTEM_BIN_DIRS.iter().map(PathBuf::from));
    if let Some(path) = path {
        directories.extend(env::split_paths(path).filter(|directory| directory.is_absolute()));
    }
    let mut found: Vec<PathBuf> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for directory in directories {
        let candidate = directory.join(name);
        if !is_executable_file(&candidate) {
            continue;
        }
        let identity = std::fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
        if seen.contains(&identity) {
            continue;
        }
        seen.push(identity);
        found.push(candidate);
    }
    found
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = env::temp_dir().join(format!(
                "wayexpand-executables-{label}-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn executable(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn own_directory_comes_before_the_user_installation_and_path() {
        let root = TempDir::new("order");
        let own = root.path().join("build");
        let user = root.path().join("user/bin");
        let on_path = root.path().join("path");
        for dir in [&own, &user, &on_path] {
            executable(&dir.join("wayexpand-ibus"));
        }
        let path = env::join_paths([&on_path]).unwrap();
        let found = candidates_in("wayexpand-ibus", Some(&own), Some(&user), Some(&path));
        assert_eq!(found.first(), Some(&own.join("wayexpand-ibus")));
        assert_eq!(found.get(1), Some(&user.join("wayexpand-ibus")));
        assert_eq!(found.last(), Some(&on_path.join("wayexpand-ibus")));
    }

    #[test]
    fn the_user_installation_is_found_without_it_on_path() {
        let root = TempDir::new("user");
        let user = root.path().join("user/bin");
        executable(&user.join("wayexpand-ibus"));
        let path = env::join_paths(["/nonexistent-wayexpand-test"]).unwrap();
        let found = candidates_in("wayexpand-ibus", None, Some(&user), Some(&path));
        assert_eq!(found, vec![user.join("wayexpand-ibus")]);
    }

    #[test]
    fn non_executables_relative_path_entries_and_duplicates_are_skipped() {
        let root = TempDir::new("skip");
        let own = root.path().join("build");
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join("wayexpand-ibus"), "not executable").unwrap();
        let user = root.path().join("user/bin");
        executable(&user.join("wayexpand-ibus"));
        let link_dir = root.path().join("link");
        fs::create_dir_all(&link_dir).unwrap();
        std::os::unix::fs::symlink(user.join("wayexpand-ibus"), link_dir.join("wayexpand-ibus"))
            .unwrap();
        let path = env::join_paths([Path::new("relative"), &link_dir]).unwrap();
        let found = candidates_in("wayexpand-ibus", Some(&own), Some(&user), Some(&path));
        assert_eq!(found, vec![user.join("wayexpand-ibus")]);
    }

    #[test]
    fn system_directories_are_recognised() {
        assert!(in_system_bin_dir(Path::new("/usr/bin/wayexpand-gui")));
        assert!(!in_system_bin_dir(Path::new(
            "/home/u/.local/bin/wayexpand-gui"
        )));
    }
}
