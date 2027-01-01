//! Secure configuration storage: atomic replacement, the advisory write lock, and parent-directory ownership and mode checks.

use super::*;

/// Replace a configuration through an opened parent directory. Once the
/// directory descriptor is acquired, an attacker cannot redirect the temp
/// file or final rename by swapping a path component between validation and
/// replacement.
#[cfg(target_os = "linux")]
pub(super) fn save_atomic_serialized_relative(
    resolved: &Path,
    file_name: &str,
    serialized: &[u8],
) -> Result<(), ConfigError> {
    save_atomic_serialized_relative_with_sync(resolved, file_name, serialized, |directory| {
        directory.sync_all()
    })
}

#[cfg(target_os = "linux")]
pub(super) fn save_atomic_serialized_relative_if_revision_matches(
    resolved: &Path,
    file_name: &str,
    serialized: &[u8],
    expected: &ConfigRevision,
) -> Result<(), ConfigError> {
    #[cfg(debug_assertions)]
    if let Some(fault) = std::env::var_os("WAYEXPAND_TEST_STORAGE_FAULT") {
        return save_with_test_fault(
            resolved,
            file_name,
            serialized,
            expected,
            &fault.to_string_lossy(),
        );
    }
    save_atomic_serialized_relative_with_revision_and_hooks(
        resolved,
        file_name,
        serialized,
        Some(expected),
        |directory| directory.sync_all(),
        || {},
        || {},
    )
}

/// A conditional save with a real commit primitive failing, for other
/// crates' integration tests (WX-1231G-02): debug builds only, selected by
/// `WAYEXPAND_TEST_STORAGE_FAULT`, so a release build never honours it.
///
/// * `sync-after-commit`: the directory sync after the replacement fails
///   (the new file is live; its durability is uncertain).
/// * `exchange-fails`: the exchange itself fails; nothing is replaced.
/// * `edit-then-rollback`: an outside edit lands in place after the
///   revision check; the exchange displaces it and swaps it back.
/// * `edit-then-rollback-fails`: the same, but the swap back fails, so
///   this save stays live and the edit is kept as a conflict file.
#[cfg(all(target_os = "linux", debug_assertions))]
fn save_with_test_fault(
    resolved: &Path,
    file_name: &str,
    serialized: &[u8],
    expected: &ConfigRevision,
    fault: &str,
) -> Result<(), ConfigError> {
    // A misspelt fault, or an edit that could not be made, must not pass for
    // a save that met its fault.
    assert!(
        [
            "sync-after-commit",
            "exchange-fails",
            "edit-then-rollback",
            "edit-then-rollback-fails",
        ]
        .contains(&fault),
        "unknown WAYEXPAND_TEST_STORAGE_FAULT {fault:?}"
    );
    let mut exchanges = 0u32;
    let mut exchange = |parent: &fs::File, from: &str, to: &str| {
        exchanges += 1;
        match (fault, exchanges) {
            ("exchange-fails", 1) | ("edit-then-rollback-fails", 2) => Err(rustix::io::Errno::IO),
            _ => real_exchange(parent, from, to),
        }
    };
    let mut sync = |directory: &fs::File| {
        if fault == "sync-after-commit" {
            Err(std::io::Error::from_raw_os_error(5))
        } else {
            directory.sync_all()
        }
    };
    let mut before_commit = || {
        if fault.starts_with("edit-then-rollback") {
            use std::io::Write;
            fs::OpenOptions::new()
                .append(true)
                .open(resolved)
                .and_then(|mut file| file.write_all(b"\n# outside edit\n"))
                .expect("the outside edit of a storage fault test");
        }
    };
    save_with_commit_ops(
        resolved,
        file_name,
        serialized,
        Some(expected),
        &mut sync,
        &mut || {},
        &mut before_commit,
        CommitOps {
            exchange: &mut exchange,
            link: &mut real_link,
            restrict: &mut real_restrict,
            point: &mut |_| {},
        },
    )
}

#[cfg(target_os = "linux")]
fn save_atomic_serialized_relative_with_sync(
    resolved: &Path,
    file_name: &str,
    serialized: &[u8],
    sync_directory: impl FnMut(&fs::File) -> std::io::Result<()>,
) -> Result<(), ConfigError> {
    save_atomic_serialized_relative_with_revision_and_hooks(
        resolved,
        file_name,
        serialized,
        None,
        sync_directory,
        || {},
        || {},
    )
}

#[cfg(target_os = "linux")]
fn save_atomic_serialized_relative_with_revision_and_hooks(
    resolved: &Path,
    file_name: &str,
    serialized: &[u8],
    expected: Option<&ConfigRevision>,
    mut sync_directory: impl FnMut(&fs::File) -> std::io::Result<()>,
    mut before_revision_check: impl FnMut(),
    mut before_commit: impl FnMut(),
) -> Result<(), ConfigError> {
    save_with_commit_ops(
        resolved,
        file_name,
        serialized,
        expected,
        &mut sync_directory,
        &mut before_revision_check,
        &mut before_commit,
        CommitOps {
            exchange: &mut real_exchange,
            link: &mut real_link,
            restrict: &mut real_restrict,
            point: &mut |_| {},
        },
    )
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn save_with_commit_ops(
    resolved: &Path,
    file_name: &str,
    serialized: &[u8],
    expected: Option<&ConfigRevision>,
    sync_directory: &mut dyn FnMut(&fs::File) -> std::io::Result<()>,
    before_revision_check: &mut dyn FnMut(),
    before_commit: &mut dyn FnMut(),
    mut ops: CommitOps<'_>,
) -> Result<(), ConfigError> {
    let parent = resolved.parent().unwrap_or_else(|| Path::new("."));
    let parent_fd = open_secure_directory(parent).map_err(|source| ConfigError::Read {
        path: parent.display().to_string(),
        source,
    })?;
    let mut last_error = None;
    for attempt in 0..16 {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let temp_name = format!(
            ".{file_name}.tmp.{}.{}.{}",
            std::process::id(),
            nonce,
            attempt
        );
        let temp_fd = match rustix::fs::openat(
            &parent_fd,
            &temp_name,
            rustix::fs::OFlags::WRONLY
                | rustix::fs::OFlags::CREATE
                | rustix::fs::OFlags::EXCL
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::from_raw_mode(0o600),
        ) {
            Ok(fd) => fd,
            Err(error) if error == rustix::io::Errno::EXIST => {
                last_error = Some(ConfigError::Read {
                    path: temp_name,
                    source: error.into(),
                });
                continue;
            }
            Err(source) => {
                return Err(ConfigError::Read {
                    path: parent.display().to_string(),
                    source: source.into(),
                });
            }
        };
        let temp_path = parent.join(&temp_name);
        // The staged file's inode, read before anything can move it: after an
        // exchange `temp_name` may hold another writer's file, which the
        // cleanup below must never delete.
        let staged_inode = match rustix::fs::fstat(&temp_fd) {
            Ok(stat) => stat.st_ino,
            Err(source) => {
                let _ = rustix::fs::unlinkat(&parent_fd, &temp_name, rustix::fs::AtFlags::empty());
                return Err(ConfigError::Read {
                    path: temp_path.display().to_string(),
                    source: source.into(),
                });
            }
        };
        let result = (|| -> Result<(), ConfigError> {
            let mut file = fs::File::from(temp_fd);
            file.write_all(serialized)
                .map_err(|source| ConfigError::Read {
                    path: temp_path.display().to_string(),
                    source,
                })?;
            file.sync_all().map_err(|source| ConfigError::Read {
                path: temp_path.display().to_string(),
                source,
            })?;
            if let Some(expected) = expected {
                // External editors do not participate in our stable advisory
                // lock. Recheck after staging and syncing the replacement so
                // edits made during that work are not silently overwritten.
                before_revision_check();
                if !Config::source_matches_revision(resolved, expected)? {
                    return Err(ConfigError::RevisionConflict);
                }
            }
            Config::validate_save_target_owner(resolved)?;
            before_commit();
            match expected {
                Some(expected) => commit_if_unchanged(
                    &parent_fd,
                    &temp_name,
                    file_name,
                    staged_inode,
                    expected,
                    resolved,
                    &mut *sync_directory,
                    ops.reborrow(),
                )?,
                None => rustix::fs::renameat(&parent_fd, &temp_name, &parent_fd, file_name)
                    .map_err(|source| ConfigError::Read {
                        path: resolved.display().to_string(),
                        source: source.into(),
                    })?,
            }
            parent_fd
                .try_clone()
                .and_then(|directory| sync_directory(&directory))
                .map_err(|source| ConfigError::CommitDurabilityUncertain {
                    path: resolved.display().to_string(),
                    source,
                })?;
            Ok(())
        })();
        if result.is_err() {
            let still_ours = rustix::fs::statat(
                &parent_fd,
                &temp_name,
                rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
            )
            .is_ok_and(|stat| stat.st_ino == staged_inode);
            if still_ours {
                let _ = rustix::fs::unlinkat(&parent_fd, &temp_name, rustix::fs::AtFlags::empty());
            }
        }
        return result;
    }
    Err(last_error.unwrap_or_else(|| ConfigError::Read {
        path: parent.display().to_string(),
        source: std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "temporary path collision",
        ),
    }))
}

/// A point inside [`commit_if_unchanged`] where tests inject a competing
/// writer.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommitPoint {
    /// The staged file was exchanged in; the displaced file is not read yet.
    Exchanged,
    /// The displaced file was an external edit; the swap back is next.
    BeforeRollback,
    /// The fallback (no `RENAME_EXCHANGE`) verified the live file; moving it
    /// aside is next.
    BeforeFallbackRename,
    /// The fallback moved the live file aside; linking ours in is next.
    FallbackMovedAside,
    /// The fallback linked ours in; the set-aside file is not read yet.
    FallbackLinked,
}

/// The filesystem primitives [`commit_if_unchanged`] uses, replaceable in
/// tests to simulate filesystems without `RENAME_EXCHANGE` or hard links and
/// failing permission changes.
#[cfg(target_os = "linux")]
struct CommitOps<'a> {
    exchange: &'a mut dyn FnMut(&fs::File, &str, &str) -> Result<(), rustix::io::Errno>,
    /// `linkat(from, to)` in the configuration directory; never replaces.
    link: &'a mut dyn FnMut(&fs::File, &str, &str) -> Result<(), rustix::io::Errno>,
    /// `fchmod` on an open conflict file.
    restrict: &'a mut dyn FnMut(&fs::File, u32) -> Result<(), rustix::io::Errno>,
    point: &'a mut dyn FnMut(CommitPoint),
}

#[cfg(target_os = "linux")]
impl CommitOps<'_> {
    fn reborrow(&mut self) -> CommitOps<'_> {
        CommitOps {
            exchange: &mut *self.exchange,
            link: &mut *self.link,
            restrict: &mut *self.restrict,
            point: &mut *self.point,
        }
    }
}

#[cfg(target_os = "linux")]
fn real_exchange(parent_fd: &fs::File, from: &str, to: &str) -> Result<(), rustix::io::Errno> {
    rustix::fs::renameat_with(
        parent_fd,
        from,
        parent_fd,
        to,
        rustix::fs::RenameFlags::EXCHANGE,
    )
}

#[cfg(target_os = "linux")]
fn real_link(parent_fd: &fs::File, from: &str, to: &str) -> Result<(), rustix::io::Errno> {
    rustix::fs::linkat(parent_fd, from, parent_fd, to, rustix::fs::AtFlags::empty())
}

#[cfg(target_os = "linux")]
fn real_restrict(file: &fs::File, mode: u32) -> Result<(), rustix::io::Errno> {
    rustix::fs::fchmod(file, rustix::fs::Mode::from_raw_mode(mode))
}

/// Install the staged `temp_name` over `file_name` only if the file it
/// replaces still holds `expected`, and never destroy a competing revision.
///
/// The revision check before this cannot make a pathname rename conditional:
/// an editor that saves (by its own atomic rename, or by writing the file in
/// place) after the check but before a plain rename would be overwritten,
/// and under load that interval is milliseconds, not a syscall (an automatic
/// legacy-ID migration during a daemon reload lost an editor's save this
/// way). So the replacement is swapped in with `RENAME_EXCHANGE`, which
/// leaves the file it displaced at `temp_name`, and that file is compared
/// with `expected`.
///
/// If it differs, an external edit landed in between. It is swapped back
/// once. Repeated inspect-and-exchange steps are not a compare-and-swap, and
/// an earlier version of this function that swapped again to "let the newest
/// edit win" could itself displace and delete a still newer save. So:
///
/// * only the file proven to be ours (by inode) is ever deleted;
/// * any other file left at `temp_name` is kept as a conflict file beside the
///   configuration, and the error names it.
///
/// Where the filesystem cannot exchange (some network and FUSE filesystems),
/// [`commit_by_set_aside`] gets the same guarantee from rename and link.
///
/// One limit remains on every path: a writer that keeps the old file open
/// and writes to it *after* the displaced copy was compared (and, being
/// unchanged, deleted) writes to a file no longer at the path. No filesystem
/// primitive can coordinate with a writer that does not take WayExpand's
/// advisory lock; `docs/GUI.md` states this.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn commit_if_unchanged(
    parent_fd: &fs::File,
    temp_name: &str,
    file_name: &str,
    ours: u64,
    expected: &ConfigRevision,
    resolved: &Path,
    sync_directory: &mut dyn FnMut(&fs::File) -> std::io::Result<()>,
    mut ops: CommitOps<'_>,
) -> Result<(), ConfigError> {
    use rustix::fs::AtFlags;
    let io_error = |source: rustix::io::Errno| ConfigError::Read {
        path: resolved.display().to_string(),
        source: source.into(),
    };
    match (ops.exchange)(parent_fd, temp_name, file_name) {
        Ok(()) => {}
        // The target disappeared after the revision check: that is a change.
        Err(rustix::io::Errno::NOENT) => return Err(ConfigError::RevisionConflict),
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS | rustix::io::Errno::OPNOTSUPP) => {
            return commit_by_set_aside(
                parent_fd,
                temp_name,
                file_name,
                ours,
                expected,
                resolved,
                sync_directory,
                ops,
            );
        }
        Err(error) => return Err(io_error(error)),
    }
    (ops.point)(CommitPoint::Exchanged);
    // `temp_name` now holds the file that was replaced.
    if displaced_is(parent_fd, temp_name, expected) {
        let _ = rustix::fs::unlinkat(parent_fd, temp_name, AtFlags::empty());
        return Ok(());
    }
    // An external edit was displaced. Put it back once, if ours is still the
    // live file; otherwise a newer edit already replaced ours and stays.
    if inode_at(parent_fd, file_name) == Some(ours) {
        (ops.point)(CommitPoint::BeforeRollback);
        // A failed swap back leaves the displaced edit at `temp_name`; it is
        // kept below like any other, and the error reports what is live.
        let _ = (ops.exchange)(parent_fd, temp_name, file_name);
    }
    // `temp_name` holds ours, or a file someone else wrote: the edit we failed
    // to put back, or a newer save the swap back displaced.
    if inode_at(parent_fd, temp_name) == Some(ours) {
        let _ = rustix::fs::unlinkat(parent_fd, temp_name, AtFlags::empty());
        return Err(ConfigError::RevisionConflict);
    }
    Err(keep_conflict(
        parent_fd,
        temp_name,
        file_name,
        ours,
        resolved,
        sync_directory,
        &mut ops,
    ))
}

/// The inode at `name`, without following a symlink.
#[cfg(target_os = "linux")]
fn inode_at(parent_fd: &fs::File, name: &str) -> Option<u64> {
    rustix::fs::statat(parent_fd, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
        .ok()
        .map(|stat| stat.st_ino)
}

/// Whether the regular file at `name` holds exactly `expected`.
#[cfg(target_os = "linux")]
fn displaced_is(parent_fd: &fs::File, name: &str, expected: &ConfigRevision) -> bool {
    read_displaced(parent_fd, name).is_some_and(|displaced| displaced == expected.0.as_bytes())
}

/// Keep the competing revision at `held` as a conflict file and build the
/// error that reports it: where it is, whether this save is live, whether it
/// could be restricted to its owner, and whether the directory change was
/// made durable.
#[cfg(target_os = "linux")]
fn keep_conflict(
    parent_fd: &fs::File,
    held: &str,
    file_name: &str,
    ours: u64,
    resolved: &Path,
    sync_directory: &mut dyn FnMut(&fs::File) -> std::io::Result<()>,
    ops: &mut CommitOps<'_>,
) -> ConfigError {
    let kept = preserve_conflict(parent_fd, held, file_name, ops);
    let durable = parent_fd
        .try_clone()
        .and_then(|directory| sync_directory(&directory))
        .is_ok();
    // Judged by inode, not by whether a rename failed: the file can be
    // deleted or replaced meanwhile.
    let replaced_live = inode_at(parent_fd, file_name) == Some(ours);
    ConfigError::RevisionConflictPreserved {
        path: resolved.display().to_string(),
        preserved: resolved.with_file_name(&kept.name).display().to_string(),
        replaced_live,
        restricted: kept.restricted,
        durable,
    }
}

/// Replace `file_name` where `RENAME_EXCHANGE` is unsupported, with the same
/// guarantee: no competing revision is destroyed.
///
/// A plain rename after re-verifying the live file cannot be conditional: an
/// editor that writes the live file in place after the comparison keeps its
/// inode, so an inode check passes and the edit is overwritten (WX-1228-01).
/// Instead:
///
/// 1. the live file is renamed aside to a private name, which captures
///    whatever is live at that instant, including a write in progress;
/// 2. ours is hard-linked in, which never replaces a name: if an editor
///    saved a new file in between, that file stays live and ours is not
///    applied;
/// 3. the set-aside file is compared with `expected` only now, after any
///    in-place write before step 1 has landed in it, and kept as a conflict
///    file unless it is exactly the loaded revision.
///
/// The configuration path is missing between steps 1 and 2; a reader then
/// sees no file, never a wrong one. Where hard links are unsupported too,
/// a conditional save is refused rather than made unconditional.
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn commit_by_set_aside(
    parent_fd: &fs::File,
    temp_name: &str,
    file_name: &str,
    ours: u64,
    expected: &ConfigRevision,
    resolved: &Path,
    sync_directory: &mut dyn FnMut(&fs::File) -> std::io::Result<()>,
    mut ops: CommitOps<'_>,
) -> Result<(), ConfigError> {
    use rustix::fs::AtFlags;
    let io_error = |source: rustix::io::Errno| ConfigError::Read {
        path: resolved.display().to_string(),
        source: source.into(),
    };
    let unsupported = || ConfigError::ConditionalSaveUnsupported {
        path: resolved.display().to_string(),
    };
    // Cheap early refusal: the live file must still be the loaded revision.
    match read_displaced(parent_fd, file_name) {
        Some(contents) if contents == expected.0.as_bytes() => {}
        Some(_) => return Err(ConfigError::RevisionConflict),
        None if inode_at(parent_fd, file_name).is_none() => {
            return Err(ConfigError::RevisionConflict)
        }
        None => return Err(io_error(rustix::io::Errno::IO)),
    }
    // Step 2 needs hard links; find out before anything moves.
    let probe = format!("{temp_name}.link");
    match (ops.link)(parent_fd, temp_name, &probe) {
        Ok(()) => {
            let _ = rustix::fs::unlinkat(parent_fd, &probe, AtFlags::empty());
        }
        Err(
            rustix::io::Errno::PERM
            | rustix::io::Errno::OPNOTSUPP
            | rustix::io::Errno::NOSYS
            | rustix::io::Errno::MLINK,
        ) => return Err(unsupported()),
        Err(error) => return Err(io_error(error)),
    }
    (ops.point)(CommitPoint::BeforeFallbackRename);
    let aside = format!("{temp_name}.previous");
    match rustix::fs::renameat_with(
        parent_fd,
        file_name,
        parent_fd,
        &aside,
        rustix::fs::RenameFlags::NOREPLACE,
    ) {
        Ok(()) => {}
        Err(rustix::io::Errno::NOENT) => return Err(ConfigError::RevisionConflict),
        // NOREPLACE unsupported here: `aside` is a fresh private name, so a
        // plain rename replaces nothing.
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS | rustix::io::Errno::OPNOTSUPP) => {
            rustix::fs::renameat(parent_fd, file_name, parent_fd, &aside).map_err(|error| {
                if error == rustix::io::Errno::NOENT {
                    ConfigError::RevisionConflict
                } else {
                    io_error(error)
                }
            })?
        }
        Err(error) => return Err(io_error(error)),
    }
    (ops.point)(CommitPoint::FallbackMovedAside);
    let linked = (ops.link)(parent_fd, temp_name, file_name);
    match linked {
        Ok(()) => {
            let _ = rustix::fs::unlinkat(parent_fd, temp_name, AtFlags::empty());
        }
        // A new file appeared at the path: it stays live, ours is not used.
        Err(rustix::io::Errno::EXIST) => {}
        // Linking worked a moment ago; put the set-aside file back without
        // replacing anything that appeared meanwhile, or keep it aside.
        Err(_) => {
            if (ops.link)(parent_fd, &aside, file_name).is_ok() {
                let _ = rustix::fs::unlinkat(parent_fd, &aside, AtFlags::empty());
                return Err(io_error(linked.unwrap_err()));
            }
        }
    }
    (ops.point)(CommitPoint::FallbackLinked);
    let applied = inode_at(parent_fd, file_name) == Some(ours);
    if displaced_is(parent_fd, &aside, expected) {
        // Only the loaded revision was set aside: ours is live, or a newer
        // save that appeared at the path is.
        let _ = rustix::fs::unlinkat(parent_fd, &aside, AtFlags::empty());
        return if applied {
            Ok(())
        } else {
            Err(ConfigError::RevisionConflict)
        };
    }
    // An external edit was set aside (an in-place write, or a save between
    // the check and step 1). Put it back once, as the exchange path does:
    // take whatever is live aside, and if that is ours, link the edit back
    // in (never replacing a newer file). Anything not proven ours is kept.
    if applied {
        let back = format!("{temp_name}.ours");
        if rustix::fs::renameat(parent_fd, file_name, parent_fd, &back).is_ok() {
            if inode_at(parent_fd, &back) == Some(ours) {
                if (ops.link)(parent_fd, &aside, file_name).is_ok() {
                    let _ = rustix::fs::unlinkat(parent_fd, &aside, AtFlags::empty());
                    let _ = rustix::fs::unlinkat(parent_fd, &back, AtFlags::empty());
                    return Err(ConfigError::RevisionConflict);
                }
                // The edit could not go back (a new file appeared, or the
                // link failed): restore ours if the path is still free, and
                // keep the edit as a conflict below. Ours is deleted only
                // once it is not needed.
                if (ops.link)(parent_fd, &back, file_name).is_ok()
                    || inode_at(parent_fd, file_name).is_some()
                {
                    let _ = rustix::fs::unlinkat(parent_fd, &back, AtFlags::empty());
                }
            } else if (ops.link)(parent_fd, &back, file_name).is_ok() {
                // A newer save replaced ours meanwhile: it goes back live.
                let _ = rustix::fs::unlinkat(parent_fd, &back, AtFlags::empty());
            } else {
                // It cannot go back without replacing something; keep it too.
                let _ = keep_conflict(
                    parent_fd,
                    &back,
                    file_name,
                    ours,
                    resolved,
                    sync_directory,
                    &mut ops,
                );
            }
        }
    }
    Err(keep_conflict(
        parent_fd,
        &aside,
        file_name,
        ours,
        resolved,
        sync_directory,
        &mut ops,
    ))
}

/// Where a competing revision was kept and whether it was restricted to its
/// owner.
#[cfg(target_os = "linux")]
struct KeptConflict {
    name: String,
    restricted: bool,
}

/// Move the file at `held` to a new `<file_name>.conflict-<time>-<pid>[-n]`
/// beside the configuration, never replacing an existing file, after
/// restricting it to its owner.
///
/// The file is moved only if it is a regular file owned by this user and its
/// permissions could be restricted; otherwise it stays at `held` (nothing
/// ever deletes a file that is not proven to be ours) and the result says it
/// was not restricted. It is also left at `held`, unrestricted or not, if no
/// conflict name could be created.
#[cfg(target_os = "linux")]
fn preserve_conflict(
    parent_fd: &fs::File,
    held: &str,
    file_name: &str,
    ops: &mut CommitOps<'_>,
) -> KeptConflict {
    use rustix::fs::{unlinkat, AtFlags, FileType, OFlags};
    let stay = |restricted| KeptConflict {
        name: held.to_owned(),
        restricted,
    };
    let Ok(descriptor) = rustix::fs::openat(
        parent_fd,
        held,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    ) else {
        return stay(false);
    };
    let descriptor = fs::File::from(descriptor);
    let Ok(stat) = rustix::fs::fstat(&descriptor) else {
        return stay(false);
    };
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_uid != rustix::process::geteuid().as_raw()
    {
        return stay(false);
    }
    // It was the live configuration a moment ago and so was already readable
    // at its own mode; never widen it, and drop group and other access in
    // case an editor saved it more openly.
    let mode = stat.st_mode & 0o7777 & !0o077;
    if (ops.restrict)(&descriptor, mode).is_err() {
        return stay(false);
    }
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default();
    let base = format!("{file_name}.conflict-{seconds}-{}", std::process::id());
    for attempt in 0..64 {
        let name = if attempt == 0 {
            base.clone()
        } else {
            format!("{base}-{attempt}")
        };
        // link() never replaces an existing name, on every filesystem.
        match (ops.link)(parent_fd, held, &name) {
            Ok(()) => {
                // If the old name cannot be removed, both names hold the same
                // restricted file; the conflict name is the one reported.
                let _ = unlinkat(parent_fd, held, AtFlags::empty());
                return KeptConflict {
                    name,
                    restricted: true,
                };
            }
            Err(rustix::io::Errno::EXIST) => {}
            Err(_) => return stay(true),
        }
    }
    stay(true)
}

/// The contents of the file at `name`, read without following a symlink.
#[cfg(target_os = "linux")]
fn read_displaced(parent_fd: &fs::File, name: &str) -> Option<Vec<u8>> {
    let descriptor = rustix::fs::openat(
        parent_fd,
        name,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NONBLOCK,
        rustix::fs::Mode::empty(),
    )
    .ok()?;
    let mut contents = Vec::new();
    fs::File::from(descriptor)
        .take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut contents)
        .ok()?;
    Some(contents)
}

#[cfg(all(test, target_os = "linux"))]
mod durability_tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn directory_sync_failure_reports_that_replacement_already_happened() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-config-durability-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.join("expansions.toml");
        fs::write(&path, b"old").unwrap();

        let error =
            save_atomic_serialized_relative_with_sync(&path, "expansions.toml", b"new", |_| {
                Err(std::io::Error::other("injected directory sync failure"))
            })
            .unwrap_err();

        assert!(matches!(
            error,
            ConfigError::CommitDurabilityUncertain { .. }
        ));
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert!(error
            .safe_summary()
            .contains("replaced, but its durability could not be confirmed"));
        fs::remove_dir_all(root).unwrap();
    }

    fn race_test_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-config-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        root
    }

    fn leftover_temporary_files(root: &Path) -> Vec<String> {
        fs::read_dir(root)
            .unwrap()
            .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
            .filter(|name| name.contains(".tmp."))
            .collect()
    }

    /// An editor's atomic save that lands after the revision check but before
    /// the commit was overwritten by the plain rename. This is how a daemon
    /// reload's legacy-ID migration lost the user's newest save under load.
    #[test]
    fn revision_checked_commit_preserves_an_editor_save_after_the_check() {
        let root = race_test_root("commit-race");
        let path = root.join("expansions.toml");
        fs::write(
            &path,
            "[[expansion]]\ntrigger = ':x'\nreplacement = 'second'\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let loaded = Config::load_versioned_once(&path).unwrap();
        let editor_text = "[[expansion]]\ntrigger = ':x'\nreplacement = 'final'\n";
        let editor_temp = root.join("expansions.toml.editor");

        let error = save_atomic_serialized_relative_with_revision_and_hooks(
            &path,
            "expansions.toml",
            b"migrated from second",
            Some(&loaded.revision),
            |directory| directory.sync_all(),
            || {},
            || {
                fs::write(&editor_temp, editor_text).unwrap();
                fs::rename(&editor_temp, &path).unwrap();
            },
        )
        .unwrap_err();

        assert!(matches!(error, ConfigError::RevisionConflict));
        assert_eq!(fs::read_to_string(&path).unwrap(), editor_text);
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    fn conflict_files(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(root)
            .unwrap()
            .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
            .filter(|name| name.contains(".conflict-"))
            .collect();
        names.sort();
        names
    }

    fn editor_save(root: &Path, text: &str) {
        let temp = root.join("expansions.toml.editor");
        fs::write(&temp, text).unwrap();
        fs::rename(&temp, root.join("expansions.toml")).unwrap();
    }

    /// A configuration holding `text`, loaded for a conditional save.
    fn race_fixture(name: &str, text: &str) -> (std::path::PathBuf, ConfigRevision) {
        let root = race_test_root(name);
        let path = root.join("expansions.toml");
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let revision = Config::load_versioned_once(&path).unwrap().revision;
        (root, revision)
    }

    fn commit_with(
        root: &Path,
        revision: &ConfigRevision,
        before_commit: &mut dyn FnMut(),
        exchange: &mut dyn FnMut(&fs::File, &str, &str) -> Result<(), rustix::io::Errno>,
        point: &mut dyn FnMut(CommitPoint),
    ) -> Result<(), ConfigError> {
        commit_with_ops(
            root,
            revision,
            before_commit,
            &mut |directory| directory.sync_all(),
            CommitOps {
                exchange,
                link: &mut real_link,
                restrict: &mut real_restrict,
                point,
            },
        )
    }

    fn commit_with_ops(
        root: &Path,
        revision: &ConfigRevision,
        before_commit: &mut dyn FnMut(),
        sync_directory: &mut dyn FnMut(&fs::File) -> std::io::Result<()>,
        ops: CommitOps<'_>,
    ) -> Result<(), ConfigError> {
        save_with_commit_ops(
            &root.join("expansions.toml"),
            "expansions.toml",
            b"ours",
            Some(revision),
            sync_directory,
            &mut || {},
            before_commit,
            ops,
        )
    }

    fn no_exchange(_: &fs::File, _: &str, _: &str) -> Result<(), rustix::io::Errno> {
        Err(rustix::io::Errno::OPNOTSUPP)
    }

    /// Every file in `root` and its contents, for "nothing was lost" checks.
    fn all_contents(root: &Path) -> Vec<String> {
        let mut contents: Vec<String> = fs::read_dir(root)
            .unwrap()
            .filter_map(|entry| fs::read_to_string(entry.unwrap().path()).ok())
            .collect();
        contents.sort();
        contents
    }

    const ORIGINAL: &str = "[[expansion]]\ntrigger = ':x'\nreplacement = 'original'\n";

    /// The audited sequence: an edit A lands before the exchange, a newer
    /// save B replaces ours just before the swap back. Swapping again "so the
    /// newest wins" could displace and delete a still newer save C. Now
    /// nothing is exchanged after the swap back: A is restored, B is kept as a
    /// conflict file, and a later save C simply becomes live.
    #[test]
    fn three_competing_saves_lose_no_revision() {
        let (root, revision) = race_fixture("three-saves", ORIGINAL);
        let error = commit_with(
            &root,
            &revision,
            &mut || editor_save(&root, "A"),
            &mut real_exchange,
            &mut |point| {
                if point == CommitPoint::BeforeRollback {
                    editor_save(&root, "B");
                }
            },
        )
        .unwrap_err();
        let ConfigError::RevisionConflictPreserved {
            preserved,
            replaced_live,
            ..
        } = &error
        else {
            panic!("expected a preserved conflict, got {error:?}");
        };
        assert!(!replaced_live);
        assert_eq!(
            fs::read_to_string(root.join("expansions.toml")).unwrap(),
            "A"
        );
        assert_eq!(fs::read_to_string(preserved).unwrap(), "B");
        let preserved_mode = fs::metadata(preserved).unwrap().permissions().mode();
        assert_eq!(preserved_mode & 0o077, 0, "conflict file must be private");
        assert!(error.safe_summary().contains(".conflict-"));
        assert!(!error.safe_summary().contains(root.to_str().unwrap()));
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        editor_save(&root, "C");
        assert_eq!(
            fs::read_to_string(root.join("expansions.toml")).unwrap(),
            "C"
        );
        fs::remove_dir_all(root).unwrap();
    }

    /// A save that replaces ours after the exchange leaves the displaced edit
    /// with nowhere to go; it used to be deleted as "superseded".
    #[test]
    fn a_displaced_edit_superseded_by_a_newer_save_is_kept() {
        let (root, revision) = race_fixture("superseded", ORIGINAL);
        let error = commit_with(
            &root,
            &revision,
            &mut || editor_save(&root, "A"),
            &mut real_exchange,
            &mut |point| {
                if point == CommitPoint::Exchanged {
                    editor_save(&root, "B");
                }
            },
        )
        .unwrap_err();
        assert!(error.is_revision_conflict());
        assert_eq!(
            fs::read_to_string(root.join("expansions.toml")).unwrap(),
            "B"
        );
        let kept = conflict_files(&root);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(fs::read_to_string(root.join(&kept[0])).unwrap(), "A");
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    /// An editor that writes in place through a descriptor opened before the
    /// save changes the displaced inode; that edit is put back.
    #[test]
    fn an_in_place_write_through_an_open_descriptor_is_put_back() {
        let (root, revision) = race_fixture("in-place", ORIGINAL);
        let mut held = fs::OpenOptions::new()
            .write(true)
            .open(root.join("expansions.toml"))
            .unwrap();
        let error = commit_with(
            &root,
            &revision,
            &mut || {},
            &mut real_exchange,
            &mut |point| {
                if point == CommitPoint::Exchanged {
                    held.set_len(0).unwrap();
                    held.write_all(b"written in place").unwrap();
                }
            },
        )
        .unwrap_err();
        assert!(matches!(error, ConfigError::RevisionConflict), "{error:?}");
        assert_eq!(
            fs::read_to_string(root.join("expansions.toml")).unwrap(),
            "written in place"
        );
        assert_eq!(conflict_files(&root), Vec::<String>::new());
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_target_deleted_before_the_commit_is_not_recreated() {
        let (root, revision) = race_fixture("deleted", ORIGINAL);
        let error = commit_with(
            &root,
            &revision,
            &mut || fs::remove_file(root.join("expansions.toml")).unwrap(),
            &mut real_exchange,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, ConfigError::RevisionConflict), "{error:?}");
        assert!(!root.join("expansions.toml").exists());
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_exchange_leaves_the_configuration_untouched() {
        let (root, revision) = race_fixture("exchange-fails", ORIGINAL);
        let error = commit_with(
            &root,
            &revision,
            &mut || {},
            &mut |_, _, _| Err(rustix::io::Errno::IO),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, ConfigError::Read { .. }), "{error:?}");
        assert_eq!(
            fs::read_to_string(root.join("expansions.toml")).unwrap(),
            ORIGINAL
        );
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    /// If the swap back fails, ours stays live; the displaced edit must be
    /// kept, and the caller told that this save's text is live.
    #[test]
    fn a_failed_rollback_keeps_the_displaced_edit() {
        let (root, revision) = race_fixture("rollback-fails", ORIGINAL);
        let mut calls = 0;
        let error = commit_with(
            &root,
            &revision,
            &mut || editor_save(&root, "A"),
            &mut |parent, from, to| {
                calls += 1;
                if calls == 1 {
                    real_exchange(parent, from, to)
                } else {
                    Err(rustix::io::Errno::IO)
                }
            },
            &mut |_| {},
        )
        .unwrap_err();
        let ConfigError::RevisionConflictPreserved {
            preserved,
            replaced_live,
            ..
        } = &error
        else {
            panic!("expected a preserved conflict, got {error:?}");
        };
        assert!(replaced_live);
        assert_eq!(fs::read(root.join("expansions.toml")).unwrap(), b"ours");
        assert_eq!(fs::read_to_string(preserved).unwrap(), "A");
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    /// A swap back that fails because the file was deleted meanwhile must
    /// not report this save's text as live.
    #[test]
    fn a_rollback_that_fails_on_a_deleted_file_does_not_claim_ours_is_live() {
        let (root, revision) = race_fixture("rollback-deleted", ORIGINAL);
        let mut calls = 0;
        let error = commit_with(
            &root,
            &revision,
            &mut || editor_save(&root, "A"),
            &mut |parent, from, to| {
                calls += 1;
                if calls == 2 {
                    fs::remove_file(root.join("expansions.toml")).unwrap();
                }
                real_exchange(parent, from, to)
            },
            &mut |_| {},
        )
        .unwrap_err();
        let ConfigError::RevisionConflictPreserved {
            preserved,
            replaced_live,
            ..
        } = &error
        else {
            panic!("expected a preserved conflict, got {error:?}");
        };
        assert!(!replaced_live);
        assert!(!root.join("expansions.toml").exists());
        assert_eq!(fs::read_to_string(preserved).unwrap(), "A");
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    /// If the displaced edit cannot be moved to a conflict name, it stays
    /// where the exchange left it, the error names it, and the save's
    /// cleanup (which deletes only its own staged file) leaves it alone.
    #[test]
    fn a_displaced_edit_that_cannot_be_moved_aside_is_left_in_place() {
        let (root, revision) = race_fixture("preserve-fails", ORIGINAL);
        // Occupy every conflict name this process could pick around now.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        for seconds in now.saturating_sub(1)..now + 3 {
            let base = format!("expansions.toml.conflict-{seconds}-{}", std::process::id());
            fs::create_dir(root.join(&base)).unwrap();
            for attempt in 1..64 {
                fs::create_dir(root.join(format!("{base}-{attempt}"))).unwrap();
            }
        }
        let error = commit_with(
            &root,
            &revision,
            &mut || editor_save(&root, "A"),
            &mut real_exchange,
            &mut |point| {
                if point == CommitPoint::BeforeRollback {
                    editor_save(&root, "B");
                }
            },
        )
        .unwrap_err();
        let ConfigError::RevisionConflictPreserved { preserved, .. } = &error else {
            panic!("expected a preserved conflict, got {error:?}");
        };
        assert!(preserved.contains(".tmp."), "{preserved}");
        assert_eq!(fs::read_to_string(preserved).unwrap(), "B");
        assert_eq!(
            fs::read_to_string(root.join("expansions.toml")).unwrap(),
            "A"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_preserved_conflict_says_whether_this_save_was_applied() {
        let error = |replaced_live| ConfigError::RevisionConflictPreserved {
            path: "/home/user/.config/wayexpand/expansions.toml".into(),
            preserved: "/home/user/.config/wayexpand/expansions.toml.conflict-1-2".into(),
            replaced_live,
            restricted: true,
            durable: true,
        };
        for (replaced_live, phrase) in [(true, "was applied"), (false, "was not applied")] {
            let error = error(replaced_live);
            assert!(error.safe_summary().contains(phrase));
            assert!(error.to_string().contains(phrase));
            assert!(error
                .safe_summary()
                .contains("expansions.toml.conflict-1-2"));
            assert!(!error.safe_summary().contains("/home/user"));
            assert!(error.is_revision_conflict());
        }
    }

    /// A failed permission restriction or directory sync is reported, never
    /// claimed as done.
    #[test]
    fn a_conflict_reports_failed_restriction_and_sync() {
        let error = |restricted, durable| ConfigError::RevisionConflictPreserved {
            path: "/home/user/.config/wayexpand/expansions.toml".into(),
            preserved: "/home/user/.config/wayexpand/expansions.toml.conflict-1-2".into(),
            replaced_live: false,
            restricted,
            durable,
        };
        // Fixed failure messages: a summary can carry a file owner's uid,
        // which CodeQL treats as sensitive in a log line.
        let summary = error(false, false).safe_summary();
        assert!(
            summary.contains("permissions could not be restricted"),
            "the summary omits the failed restriction"
        );
        assert!(
            summary.contains("may not survive a crash"),
            "the summary omits the failed sync"
        );
        let summary = error(true, true).safe_summary();
        assert!(
            !summary.contains("restricted") && !summary.contains("crash"),
            "the summary reports a failure that did not happen"
        );
        assert!(error(false, true)
            .to_string()
            .contains("could not be restricted"));
    }

    /// The exchange path: a displaced edit whose permissions cannot be
    /// restricted is not moved to a conflict name (and not deleted).
    #[test]
    fn a_displaced_edit_that_cannot_be_restricted_stays_where_it_is() {
        let (root, revision) = race_fixture("restrict-fails", ORIGINAL);
        let error = commit_with_ops(
            &root,
            &revision,
            &mut || editor_save(&root, "A"),
            &mut |directory| directory.sync_all(),
            CommitOps {
                exchange: &mut real_exchange,
                link: &mut real_link,
                restrict: &mut |_, _| Err(rustix::io::Errno::PERM),
                point: &mut |point| {
                    if point == CommitPoint::BeforeRollback {
                        editor_save(&root, "B");
                    }
                },
            },
        )
        .unwrap_err();
        let ConfigError::RevisionConflictPreserved {
            preserved,
            restricted,
            durable,
            ..
        } = &error
        else {
            panic!("expected a preserved conflict, got {error:?}");
        };
        assert!(!restricted && *durable);
        assert!(preserved.contains(".tmp."), "{preserved}");
        assert_eq!(fs::read_to_string(preserved).unwrap(), "B");
        assert_eq!(conflict_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    /// A conflict name that cannot be created (an I/O error, not a name
    /// clash) leaves the displaced edit in place, and a failed directory
    /// sync is reported as not durable.
    #[test]
    fn conflict_creation_and_sync_failures_keep_the_edit_and_say_so() {
        let (root, revision) = race_fixture("link-fails", ORIGINAL);
        let error = commit_with_ops(
            &root,
            &revision,
            &mut || editor_save(&root, "A"),
            &mut |_| Err(std::io::Error::other("injected sync failure")),
            CommitOps {
                exchange: &mut real_exchange,
                link: &mut |_, _, _| Err(rustix::io::Errno::IO),
                restrict: &mut real_restrict,
                point: &mut |point| {
                    if point == CommitPoint::BeforeRollback {
                        editor_save(&root, "B");
                    }
                },
            },
        )
        .unwrap_err();
        let ConfigError::RevisionConflictPreserved {
            preserved,
            restricted,
            durable,
            ..
        } = &error
        else {
            panic!("expected a preserved conflict, got {error:?}");
        };
        assert!(*restricted && !durable);
        assert_eq!(fs::read_to_string(preserved).unwrap(), "B");
        assert_eq!(
            fs::read_to_string(root.join("expansions.toml")).unwrap(),
            "A"
        );
        fs::remove_dir_all(root).unwrap();
    }

    /// Something that is not a regular file (here a symlink an editor put
    /// at the path) is never moved or followed, and not reported restricted.
    #[test]
    fn a_displaced_non_regular_file_is_left_alone() {
        let (root, revision) = race_fixture("symlink-displaced", ORIGINAL);
        fs::write(root.join("elsewhere"), "elsewhere").unwrap();
        let mut calls = 0;
        let error = commit_with(
            &root,
            &revision,
            &mut || {
                fs::remove_file(root.join("expansions.toml")).unwrap();
                std::os::unix::fs::symlink(root.join("elsewhere"), root.join("expansions.toml"))
                    .unwrap();
            },
            &mut |directory, from, to| {
                calls += 1;
                if calls == 1 {
                    real_exchange(directory, from, to)
                } else {
                    Err(rustix::io::Errno::IO)
                }
            },
            &mut |_| {},
        )
        .unwrap_err();
        let ConfigError::RevisionConflictPreserved {
            preserved,
            restricted,
            replaced_live,
            ..
        } = &error
        else {
            panic!("expected a preserved conflict, got {error:?}");
        };
        assert!(!restricted && *replaced_live);
        assert!(fs::symlink_metadata(preserved)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::read_to_string(root.join("elsewhere")).unwrap(),
            "elsewhere"
        );
        fs::remove_dir_all(root).unwrap();
    }

    /// A save interrupted right after the exchange (a crash, here a panic)
    /// leaves both revisions on disk: nothing removed the displaced one.
    #[test]
    fn an_interrupted_commit_destroys_no_revision() {
        for (exchange_supported, at) in [
            (true, CommitPoint::Exchanged),
            (false, CommitPoint::FallbackMovedAside),
            (false, CommitPoint::FallbackLinked),
        ] {
            let (root, revision) = race_fixture("interrupted", ORIGINAL);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                commit_with(
                    &root,
                    &revision,
                    // With an exchange, the edit is an atomic save before
                    // the commit; it ends up displaced at the staging name.
                    &mut || {
                        if exchange_supported {
                            editor_save(&root, "A");
                        }
                    },
                    &mut |directory, from, to| {
                        if exchange_supported {
                            real_exchange(directory, from, to)
                        } else {
                            no_exchange(directory, from, to)
                        }
                    },
                    &mut |point| {
                        if point == at {
                            // Without an exchange, the edit is written in
                            // place into the file that was set aside.
                            if !exchange_supported {
                                let aside = fs::read_dir(&root)
                                    .unwrap()
                                    .map(|entry| entry.unwrap().path())
                                    .find(|path| path.to_string_lossy().ends_with(".previous"))
                                    .unwrap();
                                fs::write(aside, "A").unwrap();
                            }
                            panic!("interrupted");
                        }
                    },
                )
            }));
            assert!(outcome.is_err(), "{at:?}");
            let contents = all_contents(&root);
            assert!(
                contents.iter().any(|text| text == "A"),
                "{at:?}: the edit is gone: {contents:?}"
            );
            assert!(contents.iter().any(|text| text == "ours"), "{at:?}");
            fs::remove_dir_all(root).unwrap();
        }
    }

    /// WX-1228-01: without `RENAME_EXCHANGE`, an in-place write after the
    /// live file was verified kept its inode, passed the inode check and
    /// was overwritten. Now it is captured when the live file is set aside
    /// and put back; this save is not applied.
    #[test]
    fn without_rename_exchange_an_in_place_write_after_verification_survives() {
        for at in [
            CommitPoint::BeforeFallbackRename,
            CommitPoint::FallbackLinked,
        ] {
            let (root, revision) = race_fixture("no-exchange-in-place", ORIGINAL);
            let inode = fs::metadata(root.join("expansions.toml")).unwrap().ino();
            let error = commit_with(
                &root,
                &revision,
                &mut || {},
                &mut no_exchange,
                &mut |point| {
                    if point == at {
                        // At FallbackLinked the writer still holds the file
                        // that was set aside; its write lands there.
                        let target = if at == CommitPoint::FallbackLinked {
                            fs::read_dir(&root)
                                .unwrap()
                                .map(|entry| entry.unwrap().path())
                                .find(|path| path.to_string_lossy().ends_with(".previous"))
                                .unwrap()
                        } else {
                            root.join("expansions.toml")
                        };
                        fs::write(target, "A").unwrap();
                    }
                },
            )
            .unwrap_err();
            assert!(
                matches!(error, ConfigError::RevisionConflict),
                "{at:?}: {error:?}"
            );
            assert_eq!(
                fs::read_to_string(root.join("expansions.toml")).unwrap(),
                "A",
                "{at:?}"
            );
            // The editor's own file is live again, so its open descriptor
            // still writes to the configuration.
            assert_eq!(
                fs::metadata(root.join("expansions.toml")).unwrap().ino(),
                inode
            );
            assert_eq!(
                leftover_temporary_files(&root),
                Vec::<String>::new(),
                "{at:?}"
            );
            fs::remove_dir_all(root).unwrap();
        }
    }

    /// Without `RENAME_EXCHANGE`, a file created at the path while the old
    /// one is set aside is never replaced: the link of ours fails.
    #[test]
    fn without_rename_exchange_a_save_while_set_aside_is_not_replaced() {
        let (root, revision) = race_fixture("no-exchange-new-file", ORIGINAL);
        let error = commit_with(
            &root,
            &revision,
            &mut || {},
            &mut no_exchange,
            &mut |point| {
                if point == CommitPoint::FallbackMovedAside {
                    fs::write(root.join("expansions.toml"), "A").unwrap();
                }
            },
        )
        .unwrap_err();
        assert!(matches!(error, ConfigError::RevisionConflict), "{error:?}");
        assert_eq!(
            fs::read_to_string(root.join("expansions.toml")).unwrap(),
            "A"
        );
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    /// Two external revisions without `RENAME_EXCHANGE`: one written in
    /// place into the set-aside file, one saved at the path. Both survive.
    #[test]
    fn without_rename_exchange_two_external_revisions_both_survive() {
        let (root, revision) = race_fixture("no-exchange-two", ORIGINAL);
        let error = commit_with(
            &root,
            &revision,
            &mut || {},
            &mut no_exchange,
            &mut |point| {
                if point == CommitPoint::FallbackMovedAside {
                    let aside = fs::read_dir(&root)
                        .unwrap()
                        .map(|entry| entry.unwrap().path())
                        .find(|path| path.to_string_lossy().ends_with(".previous"))
                        .unwrap();
                    fs::write(aside, "A").unwrap();
                    fs::write(root.join("expansions.toml"), "B").unwrap();
                }
            },
        )
        .unwrap_err();
        let ConfigError::RevisionConflictPreserved {
            preserved,
            replaced_live,
            ..
        } = &error
        else {
            panic!("expected a preserved conflict, got {error:?}");
        };
        assert!(!replaced_live);
        assert_eq!(fs::read_to_string(preserved).unwrap(), "A");
        assert_eq!(
            fs::read_to_string(root.join("expansions.toml")).unwrap(),
            "B"
        );
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    /// Without `RENAME_EXCHANGE` or hard links a conditional save cannot be
    /// made safe, so it is refused and nothing changes.
    #[test]
    fn without_rename_exchange_or_hard_links_a_conditional_save_is_refused() {
        let (root, revision) = race_fixture("no-links", ORIGINAL);
        let error = commit_with_ops(
            &root,
            &revision,
            &mut || {},
            &mut |directory| directory.sync_all(),
            CommitOps {
                exchange: &mut no_exchange,
                link: &mut |_, _, _| Err(rustix::io::Errno::PERM),
                restrict: &mut real_restrict,
                point: &mut |_| {},
            },
        )
        .unwrap_err();
        assert!(
            matches!(error, ConfigError::ConditionalSaveUnsupported { .. }),
            "{error:?}"
        );
        assert!(error.is_unwritable_target());
        assert!(!error.safe_summary().contains(&root.display().to_string()));
        assert_eq!(
            fs::read_to_string(root.join("expansions.toml")).unwrap(),
            ORIGINAL
        );
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn without_rename_exchange_an_unchanged_file_is_replaced() {
        let (root, revision) = race_fixture("no-exchange", ORIGINAL);
        commit_with(
            &root,
            &revision,
            &mut || {},
            &mut |_, _, _| Err(rustix::io::Errno::INVAL),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(root.join("expansions.toml")).unwrap(), b"ours");
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    /// Without `RENAME_EXCHANGE` the conditional write is not silently made
    /// unconditional: a change made before the final re-verification wins.
    #[test]
    fn without_rename_exchange_an_edit_before_the_rename_wins() {
        for change_at_verification in [false, true] {
            let (root, revision) = race_fixture("no-exchange-race", ORIGINAL);
            let error = commit_with(
                &root,
                &revision,
                &mut || {
                    if !change_at_verification {
                        editor_save(&root, "A");
                    }
                },
                &mut |_, _, _| Err(rustix::io::Errno::OPNOTSUPP),
                &mut |point| {
                    if change_at_verification && point == CommitPoint::BeforeFallbackRename {
                        editor_save(&root, "A");
                    }
                },
            )
            .unwrap_err();
            assert!(matches!(error, ConfigError::RevisionConflict), "{error:?}");
            assert_eq!(
                fs::read_to_string(root.join("expansions.toml")).unwrap(),
                "A"
            );
            assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn revision_checked_commit_replaces_an_unchanged_file() {
        let root = race_test_root("commit-unchanged");
        let path = root.join("expansions.toml");
        fs::write(
            &path,
            "[[expansion]]\ntrigger = ':x'\nreplacement = 'old'\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let loaded = Config::load_versioned_once(&path).unwrap();

        save_atomic_serialized_relative_if_revision_matches(
            &path,
            "expansions.toml",
            b"new",
            &loaded.revision,
        )
        .unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(leftover_temporary_files(&root), Vec::<String>::new());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn revision_checked_commit_preserves_external_edit_during_temp_staging() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let root = std::env::temp_dir().join(format!(
            "wayexpand-config-external-race-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let path = root.join("expansions.toml");
        Config::parse("[[expansion]]\ntrigger = ':x'\nreplacement = 'initial'\n")
            .unwrap()
            .save_atomic(&path)
            .unwrap();
        let loaded = Config::load_versioned(&path).unwrap();
        let mut external = loaded.config.clone();
        external.expansion[0].replacement = "external edit".into();
        let external_text = toml::to_string_pretty(&external).unwrap();
        let file_name = path.file_name().unwrap().to_str().unwrap();

        let error = save_atomic_serialized_relative_with_revision_and_hooks(
            &path,
            file_name,
            b"replacement from GUI",
            Some(&loaded.revision),
            |directory| directory.sync_all(),
            || fs::write(&path, &external_text).unwrap(),
            || {},
        )
        .unwrap_err();

        assert!(matches!(error, ConfigError::RevisionConflict));
        assert_eq!(fs::read_to_string(&path).unwrap(), external_text);
        assert_eq!(
            Config::load(&path).unwrap().expansion[0].replacement,
            "external edit"
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(target_os = "linux")]
pub(super) fn open_secure_directory(path: &Path) -> std::io::Result<fs::File> {
    let root = rustix::fs::open(
        "/",
        rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    let relative = path.strip_prefix("/").unwrap_or(path);
    let directory = rustix::fs::openat2(
        &root,
        relative,
        rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
        rustix::fs::ResolveFlags::BENEATH | rustix::fs::ResolveFlags::NO_SYMLINKS,
    );
    match directory {
        Ok(directory) => Ok(fs::File::from(directory)),
        // Older kernels and some seccomp profiles reject openat2. Walk each
        // component using directory descriptors and O_NOFOLLOW instead; this
        // retains the no-symlink guarantee rather than falling back to a
        // path-based open.
        Err(error)
            if error == rustix::io::Errno::NOSYS
                || error == rustix::io::Errno::PERM
                || error == rustix::io::Errno::INVAL =>
        {
            open_secure_directory_walk(root, relative)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
fn open_secure_directory_walk(root: OwnedFd, relative: &Path) -> std::io::Result<fs::File> {
    let mut current = root;
    for component in relative.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "configuration path must not contain dot components",
            ));
        }
        current = rustix::fs::openat(
            &current,
            component.as_os_str(),
            rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC
                | rustix::fs::OFlags::NOFOLLOW,
            rustix::fs::Mode::empty(),
        )?;
    }
    Ok(fs::File::from(current))
}

#[cfg(all(test, target_os = "linux"))]
mod fallback_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn descriptor_walk_accepts_directories_and_rejects_symlinks() {
        let root_path = std::env::temp_dir().join(format!(
            "wayexpand-openat-fallback-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let real = root_path.join("real");
        fs::create_dir_all(&real).unwrap();
        symlink(&real, root_path.join("linked")).unwrap();

        let root_fd = rustix::fs::open(
            "/",
            rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        let relative_root = root_path.strip_prefix("/").unwrap();
        assert!(open_secure_directory_walk(root_fd.try_clone().unwrap(), relative_root).is_ok());
        assert!(open_secure_directory_walk(root_fd, &relative_root.join("linked")).is_err());

        fs::remove_file(root_path.join("linked")).unwrap();
        fs::remove_dir(&real).unwrap();
        fs::remove_dir(root_path).unwrap();
    }

    #[test]
    fn config_lock_rejects_hard_linked_lock_files() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-hardlink-lock-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let target = root.join("expansions.toml");
        let lock_path = root.join(".expansions.toml.wayexpand.lock");
        let linked_path = root.join("linked-lock");
        fs::write(&lock_path, b"").unwrap();
        fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&lock_path, &linked_path).unwrap();

        assert!(matches!(
            ConfigWriteLock::acquire(&target),
            Err(ConfigError::InsecurePermissions { .. })
        ));

        fs::remove_file(linked_path).unwrap();
        fs::remove_file(lock_path).unwrap();
        fs::remove_dir(root).unwrap();
    }
}

pub(super) fn resolve_config_target(path: &Path) -> Result<std::path::PathBuf, ConfigError> {
    match fs::canonicalize(path) {
        Ok(resolved) => Ok(resolved),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let parent = fs::canonicalize(parent).map_err(|source| ConfigError::Read {
                path: parent.display().to_string(),
                source,
            })?;
            let file_name = path.file_name().ok_or_else(|| ConfigError::Read {
                path: path.display().to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "configuration path has no file name",
                ),
            })?;
            Ok(parent.join(file_name))
        }
        Err(source) => Err(ConfigError::Read {
            path: path.display().to_string(),
            source,
        }),
    }
}

pub(crate) struct ConfigWriteLock {
    _file: fs::File,
}

impl ConfigWriteLock {
    pub(crate) fn acquire(target: &Path) -> Result<Self, ConfigError> {
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("expansions.toml");
        let lock_path = parent.join(format!(".{name}.wayexpand.lock"));
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&lock_path)
            .map_err(|source| ConfigError::Read {
                path: lock_path.display().to_string(),
                source,
            })?;
        let metadata = file.metadata().map_err(|source| ConfigError::Read {
            path: lock_path.display().to_string(),
            source,
        })?;
        let uid = rustix::process::geteuid().as_raw();
        if !metadata.file_type().is_file() {
            return Err(ConfigError::NotRegular {
                path: lock_path.display().to_string(),
            });
        }
        if metadata.uid() != uid {
            return Err(ConfigError::InsecureOwner {
                path: lock_path.display().to_string(),
                uid: metadata.uid(),
            });
        }
        let mode = metadata.permissions().mode() & 0o777;
        if mode != 0o600 || metadata.nlink() != 1 {
            return Err(ConfigError::InsecurePermissions {
                path: lock_path.display().to_string(),
                mode,
            });
        }
        let deadline = Instant::now() + CONFIG_LOCK_TIMEOUT;
        loop {
            // SAFETY: `file` remains alive for this guard's lifetime and owns
            // a valid descriptor. flock does not retain the pointer.
            let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if result == 0 {
                return Ok(Self { _file: file });
            }
            let source = std::io::Error::last_os_error();
            if source
                .raw_os_error()
                .is_some_and(|error| error == libc::EWOULDBLOCK || error == libc::EAGAIN)
            {
                if Instant::now() >= deadline {
                    return Err(ConfigError::Busy {
                        path: lock_path.display().to_string(),
                    });
                }
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            if source.kind() != std::io::ErrorKind::Interrupted {
                return Err(ConfigError::Read {
                    path: lock_path.display().to_string(),
                    source,
                });
            }
        }
    }
}

pub(super) fn validate_parent_directories(path: &Path) -> Result<(), ConfigError> {
    let mut current = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let current_uid = rustix::process::geteuid().as_raw();
    loop {
        let metadata = fs::metadata(current).map_err(|source| ConfigError::Read {
            path: current.display().to_string(),
            source,
        })?;
        if !metadata.is_dir() {
            return Err(ConfigError::Read {
                path: current.display().to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotADirectory,
                    "configuration parent is not a directory",
                ),
            });
        }
        let mode = metadata.permissions().mode() & 0o7777;
        let uid = metadata.uid();
        // Skip ownership check for system directories (/home, /) where UID
        // remapping in containers may cause unexpected ownership. User-owned
        // config directories still validate strictly.
        let is_system_dir = current == Path::new("/") || current == Path::new("/home");
        if !is_system_dir && uid != current_uid && uid != 0 {
            return Err(ConfigError::InsecureParentOwner {
                path: current.display().to_string(),
                uid,
            });
        }
        // Trust is determined by writeability, not ownership. A root-owned
        // directory with group/other write bits is still replaceable by an
        // unprivileged user and must be rejected unless sticky protection is
        // present. The filesystem root is normally 0755, so it needs no
        // special exemption.
        if !parent_mode_is_secure(mode) {
            return Err(ConfigError::InsecureParent {
                path: current.display().to_string(),
                mode,
            });
        }
        // NOTE: We intentionally do NOT stop at the first user-owned directory.
        // While a secure user-owned directory itself cannot be swapped
        // (it requires write access to its parent), a world-writable,
        // non-sticky parent directory can still allow another user to
        // rename/replace that directory entry.
        //
        // Example: /shared is world-writable and non-sticky, /shared/stephan
        // is 0700 and owned by stephan. A different user CAN rename
        // /shared/stephan to /shared/stephan.bak and create a new
        // /shared/stephan pointing to attacker-controlled config.
        //
        // Similarly, a root-owned world-writable parent can be exploited even
        // though the child is root-owned. We validate all ancestors including
        // the root-owned filesystem root ("/"), accepting it as a terminal
        // trust anchor since the filesystem itself is the trust boundary.
        // In containerized/namespaced environments, this prevents false
        // rejections while maintaining protection against directory swaps.
        //
        // Linux save operations additionally open this parent with openat2
        // and perform temp creation/replacement relative to that descriptor.
        // The path walk remains here for portable validation and diagnostics.
        if current == Path::new("/") {
            // Reached filesystem root. Root-owned "/" is a trust anchor.
            // In systemd private namespaces, uid 65534 (overflow) may appear;
            // accept it as validation is constrained to namespace boundary.
            break;
        }
        current = current.parent().unwrap_or_else(|| Path::new("/"));
    }
    Ok(())
}

/// A root-owned config only represents administrator-managed policy when an
/// unprivileged directory owner cannot replace its directory entry. Require
/// every directory in its ancestry to be root-owned; the ordinary parent
/// validator separately checks permissions and sticky-directory semantics.
pub(super) fn validate_root_managed_parent_chain(path: &Path) -> Result<(), ConfigError> {
    let mut current = path.parent().unwrap_or_else(|| Path::new("/"));
    loop {
        let metadata = fs::metadata(current).map_err(|source| ConfigError::Read {
            path: current.display().to_string(),
            source,
        })?;
        if !metadata.is_dir() {
            return Err(ConfigError::Read {
                path: current.display().to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotADirectory,
                    "configuration parent is not a directory",
                ),
            });
        }
        if !root_managed_parent_owner_allowed(metadata.uid()) {
            return Err(ConfigError::InsecureParentOwner {
                path: current.display().to_string(),
                uid: metadata.uid(),
            });
        }
        if current == Path::new("/") {
            break;
        }
        current = current.parent().unwrap_or_else(|| Path::new("/"));
    }
    Ok(())
}

pub(super) fn root_managed_parent_owner_allowed(uid: u32) -> bool {
    uid == 0
}

pub(super) fn root_owned_target_requires_admin(target_uid: u32, current_uid: u32) -> bool {
    target_uid == 0 && current_uid != 0
}

pub(super) fn parent_mode_is_secure(mode: u32) -> bool {
    mode & 0o022 == 0 || mode & 0o1000 != 0
}
