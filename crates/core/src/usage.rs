//! Local-only usage statistics.
//!
//! Records which snippets expand, by stable snippet ID, never typed or
//! inserted text: counts, character totals, last use, and per-day totals.
//! The file lives next to the configuration (mode 0600) and is never sent
//! anywhere. `settings.usage_stats = false` turns recording off.

use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::{AppFilter, Config, MatchMode};

const USAGE_FILE: &str = "usage-stats.json";
use crate::limits::MAX_USAGE_FILE_BYTES;
const MAX_DAILY_ENTRIES: usize = 400;
const MAX_SNIPPET_ENTRIES: usize = 20_000;
const SECONDS_PER_DAY: u64 = 86_400;
const USAGE_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
static USAGE_EVENT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Latest process-local sequence assigned to an applied expansion event.
/// Hosts can use this to establish a precise boundary for clearing buffered
/// usage events without coupling the engine to a persistence worker.
pub fn latest_usage_event_sequence() -> u64 {
    USAGE_EVENT_SEQUENCE.load(Ordering::Acquire)
}

pub(crate) fn next_usage_event_sequence() -> u64 {
    USAGE_EVENT_SEQUENCE
        .fetch_add(1, Ordering::AcqRel)
        .saturating_add(1)
}

struct UsageLock(fs::File);

impl UsageLock {
    fn acquire(path: &Path) -> std::io::Result<Self> {
        let parent = parent_directory(path);
        let name = path
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new(USAGE_FILE));
        let lock_path = parent.join(format!(".{}.wayexpand.lock", name.to_string_lossy()));
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&lock_path)?;
        let metadata = file.metadata()?;
        if !metadata.file_type().is_file()
            || metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.permissions().mode() & 0o777 != 0o600
            || metadata.nlink() != 1
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "usage statistics lock has unsafe type, owner, or permissions",
            ));
        }

        let deadline = Instant::now() + USAGE_LOCK_TIMEOUT;
        loop {
            // SAFETY: `file` owns a live descriptor for the lock file.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Self(file));
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EWOULDBLOCK)
                && error.raw_os_error() != Some(libc::EAGAIN)
            {
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out waiting for usage statistics lock",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for UsageLock {
    fn drop(&mut self) {
        // SAFETY: this descriptor is owned by the guard and holds the lock.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// One applied expansion, as recorded by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageEvent {
    pub snippet_id: String,
    /// Characters the user typed for the trigger.
    pub typed_chars: usize,
    /// Characters the expansion inserted.
    pub inserted_chars: usize,
    pub unix_timestamp: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetUsage {
    pub count: u64,
    pub chars_typed: u64,
    pub chars_inserted: u64,
    pub last_used: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageStats {
    #[serde(default)]
    pub snippets: BTreeMap<String, SnippetUsage>,
    /// Expansions per UTC day (`YYYY-MM-DD`).
    #[serde(default)]
    pub daily: BTreeMap<String, u64>,
}

/// Result of replacing the statistics file. A directory-sync failure occurs
/// after the rename, so the replacement is visible but its crash durability
/// is uncertain and must not be blindly retried as a failed write.
#[derive(Debug)]
pub struct UsageSaveOutcome {
    pub serialized_bytes: u64,
    pub directory_sync_error: Option<std::io::Error>,
}

/// Where usage statistics for `config_path` are kept.
pub fn usage_stats_path(config_path: &Path) -> PathBuf {
    parent_directory(config_path).join(USAGE_FILE)
}

impl UsageStats {
    /// Load local statistics. A missing file is a fresh installation; other
    /// I/O, size, and parse failures remain errors so callers cannot silently
    /// discard history or overwrite a damaged file on the next flush.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let opened = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path);
        let file = match opened {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match fs::symlink_metadata(path) {
                    Err(metadata_error)
                        if metadata_error.kind() == std::io::ErrorKind::NotFound =>
                    {
                        return Ok(Self::default())
                    }
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "usage statistics path is a symlink",
                        ))
                    }
                    Ok(_) => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "usage statistics path could not be opened as a regular file",
                        ))
                    }
                    Err(metadata_error) => return Err(metadata_error),
                }
            }
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        if !metadata.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "usage statistics path is not a regular file",
            ));
        }
        if metadata.len() > MAX_USAGE_FILE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "usage statistics file exceeds the size limit",
            ));
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.take(MAX_USAGE_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_USAGE_FILE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "usage statistics file exceeds the size limit",
            ));
        }
        serde_json::from_slice(&bytes).map_err(|error| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("usage statistics file is malformed: {error}"),
            )
        })
    }

    pub fn record(&mut self, event: &UsageEvent) {
        let entry = self.snippets.entry(event.snippet_id.clone()).or_default();
        entry.count = entry.count.saturating_add(1);
        entry.chars_typed = entry.chars_typed.saturating_add(event.typed_chars as u64);
        entry.chars_inserted = entry
            .chars_inserted
            .saturating_add(event.inserted_chars as u64);
        entry.last_used = entry.last_used.max(event.unix_timestamp);
        let day = crate::template::format_date(event.unix_timestamp);
        let total = self.daily.entry(day).or_default();
        *total = total.saturating_add(1);
        self.enforce_limits();
    }

    /// Merge pre-aggregated counters without reconstructing individual
    /// events. Used by the daemon's asynchronous persistence worker.
    pub fn merge(&mut self, delta: &UsageStats) {
        for (id, incoming) in &delta.snippets {
            let usage = self.snippets.entry(id.clone()).or_default();
            usage.count = usage.count.saturating_add(incoming.count);
            usage.chars_typed = usage.chars_typed.saturating_add(incoming.chars_typed);
            usage.chars_inserted = usage.chars_inserted.saturating_add(incoming.chars_inserted);
            usage.last_used = usage.last_used.max(incoming.last_used);
        }
        for (day, count) in &delta.daily {
            let total = self.daily.entry(day.clone()).or_default();
            *total = total.saturating_add(*count);
        }
        self.enforce_limits();
    }

    fn enforce_limits(&mut self) {
        while self.daily.len() > MAX_DAILY_ENTRIES {
            self.daily.pop_first();
        }
        if self.snippets.len() > MAX_SNIPPET_ENTRIES {
            let excess = self.snippets.len() - MAX_SNIPPET_ENTRIES;
            if excess == 1 {
                // The common boundary case needs only one linear scan; avoid
                // copying and sorting every ID just to evict a single entry.
                if let Some(id) = self
                    .snippets
                    .iter()
                    .min_by(|(left_id, left), (right_id, right)| {
                        (left.last_used, *left_id).cmp(&(right.last_used, *right_id))
                    })
                    .map(|(id, _)| id.clone())
                {
                    self.snippets.remove(&id);
                }
            } else {
                // Partition around the oldest `excess` entries instead of
                // sorting the complete collection. Keep borrowed IDs in the
                // selection buffer and allocate only the IDs we will remove.
                let mut by_age: Vec<(u64, &str)> = self
                    .snippets
                    .iter()
                    .map(|(id, usage)| (usage.last_used, id.as_str()))
                    .collect();
                by_age.select_nth_unstable(excess);
                let evicted: Vec<String> = by_age[..excess]
                    .iter()
                    .map(|(_, id)| (*id).to_owned())
                    .collect();
                for id in evicted {
                    self.snippets.remove(&id);
                }
            }
        }
    }

    /// Write atomically with mode 0600. An error about syncing the parent
    /// directory occurs after rename, when the new file is already visible;
    /// reload it before retrying if durability is uncertain.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let _lock = UsageLock::acquire(path)?;
        let outcome = self.save_locked(path)?;
        outcome.directory_sync_error.map_or(Ok(()), |error| {
            Err(std::io::Error::new(
                error.kind(),
                format!(
                    "usage statistics file was replaced, but directory durability is uncertain; reload before retrying: {error}"
                ),
            ))
        })
    }

    /// Merge pending daemon counters with the current file under one lock, so
    /// concurrent `stats --clear` cannot race a load/merge/save cycle.
    /// A directory-sync error is reported after rename, so the merged counters
    /// may already be visible. Do not retry that error as a failed merge; use
    /// [`merge_and_save_measured`](Self::merge_and_save_measured) when the
    /// caller needs to inspect the post-rename durability outcome directly.
    pub fn merge_and_save(path: &Path, delta: &UsageStats) -> std::io::Result<()> {
        let outcome = Self::merge_and_save_measured(path, delta)?;
        outcome.directory_sync_error.map_or(Ok(()), |error| {
            Err(std::io::Error::new(
                error.kind(),
                format!(
                    "usage counters were merged and the file was replaced, but directory durability is uncertain; do not retry this merge: {error}"
                ),
            ))
        })
    }

    /// Merge and save, returning the number of bytes serialized for this
    /// atomic replacement so hosts can measure persistence write volume.
    pub fn merge_and_save_measured(
        path: &Path,
        delta: &UsageStats,
    ) -> std::io::Result<UsageSaveOutcome> {
        let _lock = UsageLock::acquire(path)?;
        let mut current = Self::load(path)?;
        current.merge(delta);
        current.save_locked(path)
    }

    /// Clear the statistics file while excluding concurrent daemon flushes.
    /// If syncing the parent directory fails, the file has already been
    /// removed but the removal may not survive sudden power loss.
    pub fn clear(path: &Path) -> std::io::Result<bool> {
        let _lock = UsageLock::acquire(path)?;
        match fs::remove_file(path) {
            Ok(()) => {
                fs::File::open(parent_directory(path))?.sync_all()?;
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn save_locked(&self, path: &Path) -> std::io::Result<UsageSaveOutcome> {
        let parent = parent_directory(path);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temporary = parent.join(format!(".{USAGE_FILE}.{}.{nonce}.tmp", std::process::id()));
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        let serialized_bytes = bytes.len() as u64;
        {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&temporary)?;
            if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
                drop(file);
                let _ = fs::remove_file(&temporary);
                return Err(error);
            }
        }
        if let Err(error) = fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        if let Err(error) = fs::rename(&temporary, path) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        let directory_sync_error = fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .err();
        Ok(UsageSaveOutcome {
            serialized_bytes,
            directory_sync_error,
        })
    }

    /// Summarize statistics against the current library.
    pub fn report(&self, config: &Config, now: u64, days: u64) -> UsageReport {
        let since = now.saturating_sub(days.saturating_mul(SECONDS_PER_DAY));
        let since_day = crate::template::format_date(since);
        let expansions = self
            .daily
            .iter()
            .filter(|(day, _)| day.as_str() >= since_day.as_str())
            .map(|(_, count)| *count)
            .fold(0_u64, u64::saturating_add);
        let mut top: Vec<UsageLine> = Vec::new();
        let mut unused = Vec::new();
        let mut keystrokes_avoided: u64 = 0;
        let unused_before = now.saturating_sub(90 * SECONDS_PER_DAY);
        for expansion in config
            .expansion
            .iter()
            .filter(|expansion| expansion.is_keyboard_matchable())
        {
            match self.snippets.get(&expansion.id) {
                Some(usage) => {
                    keystrokes_avoided = keystrokes_avoided
                        .saturating_add(usage.chars_inserted.saturating_sub(usage.chars_typed));
                    top.push(UsageLine {
                        trigger: expansion.trigger.clone(),
                        count: usage.count,
                        last_used: usage.last_used,
                    });
                    if usage.last_used < unused_before {
                        unused.push(expansion.trigger.clone());
                    }
                }
                None => unused.push(expansion.trigger.clone()),
            }
        }
        top.sort_by(|left, right| {
            right
                .count
                .cmp(&left.count)
                .then_with(|| left.trigger.cmp(&right.trigger))
        });
        top.truncate(10);
        UsageReport {
            days,
            expansions,
            keystrokes_avoided,
            top,
            unused_90_days: unused,
            trigger_risks: trigger_risks(config),
            duplicate_content: duplicate_static_content(config),
        }
    }
}

#[cfg(test)]
mod locking_tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    fn event(id: &str) -> UsageEvent {
        UsageEvent {
            snippet_id: id.into(),
            typed_chars: 1,
            inserted_chars: 3,
            unix_timestamp: 1_700_000_000,
        }
    }

    #[test]
    fn missing_usage_file_starts_empty_but_corruption_is_preserved() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-usage-corruption-{}-{suffix}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(USAGE_FILE);
        assert_eq!(UsageStats::load(&path).unwrap(), UsageStats::default());

        let corrupted = br#"{"snippets": "not-a-map"}"#;
        fs::write(&path, corrupted).unwrap();
        let mut delta = UsageStats::default();
        delta.record(&event("new"));
        let error = UsageStats::merge_and_save(&path, &delta).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(UsageStats::load(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), corrupted);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn measured_merge_and_save_returns_the_outcome_for_the_visible_replacement() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-usage-outcome-{}-{suffix}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(USAGE_FILE);
        let mut delta = UsageStats::default();
        delta.record(&event("example"));

        let outcome = UsageStats::merge_and_save_measured(&path, &delta).unwrap();

        assert!(outcome.serialized_bytes > 0);
        assert!(outcome.directory_sync_error.is_none());
        assert_eq!(
            UsageStats::load(&path).unwrap().snippets["example"].count,
            1
        );
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn save_and_merge_sync_the_current_directory_for_bare_relative_paths() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!(
            "wayexpand-relative-usage-{}-{suffix}.json",
            std::process::id()
        );
        let path = PathBuf::from(&name);
        let lock_path = PathBuf::from(format!(".{name}.wayexpand.lock"));

        let mut initial = UsageStats::default();
        initial.record(&event("example"));
        initial.save(&path).unwrap();

        let mut delta = UsageStats::default();
        delta.record(&event("example"));
        UsageStats::merge_and_save(&path, &delta).unwrap();

        assert_eq!(
            UsageStats::load(&path).unwrap().snippets["example"].count,
            2
        );
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(lock_path);
    }

    #[test]
    fn oversized_usage_file_is_rejected_without_replacement() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-usage-oversized-{}-{suffix}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(USAGE_FILE);
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_USAGE_FILE_BYTES + 1).unwrap();

        assert_eq!(
            UsageStats::load(&path).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.len(), MAX_USAGE_FILE_BYTES + 1);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn dangling_usage_symlink_is_not_treated_as_a_missing_file() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-usage-dangling-link-{}-{suffix}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(USAGE_FILE);
        let missing_target = directory.join("not-created");
        std::os::unix::fs::symlink(&missing_target, &path).unwrap();
        let mut delta = UsageStats::default();
        delta.record(&event("kept"));

        assert_ne!(
            UsageStats::load(&path).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        assert!(UsageStats::merge_and_save(&path, &delta).is_err());
        assert_eq!(fs::read_link(&path).unwrap(), missing_target);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn concurrent_clear_and_flush_never_resurrect_pre_clear_statistics() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-usage-clear-race-{}-{suffix}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(USAGE_FILE);
        let mut before_clear = UsageStats::default();
        before_clear.record(&event("old"));
        before_clear.save(&path).unwrap();

        let barrier = Arc::new(Barrier::new(3));
        let clear_path = path.clone();
        let clear_barrier = Arc::clone(&barrier);
        let clear = std::thread::spawn(move || {
            clear_barrier.wait();
            UsageStats::clear(&clear_path).unwrap();
        });

        let flush_path = path.clone();
        let flush_barrier = Arc::clone(&barrier);
        let flush = std::thread::spawn(move || {
            let mut delta = UsageStats::default();
            delta.record(&event("new"));
            flush_barrier.wait();
            UsageStats::merge_and_save(&flush_path, &delta).unwrap();
        });
        barrier.wait();
        clear.join().unwrap();
        flush.join().unwrap();

        let after_race = UsageStats::load(&path).unwrap();
        assert!(!after_race.snippets.contains_key("old"));
        if let Some(new_usage) = after_race.snippets.get("new") {
            assert_eq!(new_usage.count, 1);
        }
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn usage_lock_refuses_symlinks_without_touching_the_target() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-usage-lock-symlink-{}-{suffix}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(USAGE_FILE);
        let victim = directory.join("victim");
        fs::write(&victim, b"do not modify").unwrap();
        let lock_path = directory.join(format!(".{USAGE_FILE}.wayexpand.lock"));
        std::os::unix::fs::symlink(&victim, &lock_path).unwrap();

        assert!(UsageStats::clear(&path).is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"do not modify");
        let _ = fs::remove_dir_all(directory);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsageLine {
    pub trigger: String,
    pub count: u64,
    pub last_used: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsageReport {
    pub days: u64,
    /// Expansions in the last `days` days.
    pub expansions: u64,
    /// Inserted minus typed characters, over all recorded use.
    pub keystrokes_avoided: u64,
    pub top: Vec<UsageLine>,
    /// Enabled snippets never used, or not used in 90 days.
    pub unused_90_days: Vec<String>,
    pub trigger_risks: Vec<TriggerRisk>,
    /// Enabled static snippets with identical replacement text. Templates and
    /// command-backed snippets are excluded because their output is dynamic.
    pub duplicate_content: Vec<Vec<String>>,
}

fn duplicate_static_content(config: &Config) -> Vec<Vec<String>> {
    let mut by_content: std::collections::HashMap<&str, Vec<String>> =
        std::collections::HashMap::new();
    for expansion in config.expansion.iter().filter(|expansion| {
        expansion.is_keyboard_matchable()
            && expansion.command.is_none()
            && !expansion.replacement.contains("{{")
    }) {
        by_content
            .entry(&expansion.replacement)
            .or_default()
            .push(expansion.trigger.clone());
    }
    let mut duplicates: Vec<Vec<String>> = by_content
        .into_values()
        .filter(|triggers| triggers.len() > 1)
        .collect();
    for triggers in &mut duplicates {
        triggers.sort();
    }
    duplicates.sort();
    duplicates
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TriggerRisk {
    pub trigger: String,
    pub reason: String,
}

/// A note about a hotkey or the undo chord: one that can never run, or two
/// that may name the same key (WX-1229-06/07).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HotkeyNote {
    pub chord: String,
    pub reason: String,
}

/// Notes about enabled hotkeys and the undo chord that validation accepts
/// but that may not behave as written: a key name no backend reports, so
/// the binding never runs; or two bindings with Shift held whose keys are a
/// digit and a symbol, which several layouts put on one key (Shift+1 types
/// `!` on a US layout, `1` on a French one). When one key carries both
/// names, the binding naming the symbol it types runs and the daemon
/// reports the other as shadowed; which pairs collide depends on the active
/// layout, so this is only a note.
pub fn hotkey_notes(config: &Config) -> Vec<HotkeyNote> {
    let mut bindings: Vec<(String, crate::KeyChord)> = config
        .hotkey
        .iter()
        .filter(|hotkey| hotkey.enabled)
        .map(|hotkey| hotkey.chord.as_str())
        .chain(config.settings.undo_chord.as_deref())
        .filter_map(|text| Some((text.to_owned(), crate::KeyChord::parse(text).ok()?)))
        .collect();
    bindings.dedup_by(|left, right| left.0 == right.0);
    let mut notes = Vec::new();
    for (text, chord) in &bindings {
        if !chord.key_is_known() {
            notes.push(HotkeyNote {
                chord: text.clone(),
                reason: format!(
                    "{} is not a key name the keyboard reports, so this binding never runs; \
                     use an XKB keysym name such as exclam, slash or F5",
                    chord.key
                ),
            });
        }
    }
    let is_digit = |key: &str| key.len() == 1 && key.as_bytes()[0].is_ascii_digit();
    // A Latin-1 symbol other than a letter or digit (EXCLAM, AMPERSAND,
    // EACUTE, SECTION): what a number-row key types on some level.
    let is_symbol = |key: &str| {
        (0x20u32..=0xff).any(|raw| {
            !char::from(raw as u8).is_ascii_alphanumeric()
                && xkeysym::Keysym::new(raw)
                    .name()
                    .is_some_and(|name| name.trim_start_matches("XK_").eq_ignore_ascii_case(key))
        })
    };
    for (index, (text, chord)) in bindings.iter().enumerate() {
        for (other_text, other) in &bindings[index + 1..] {
            let digit_and_symbol = (is_digit(&chord.key) && is_symbol(&other.key))
                || (is_symbol(&chord.key) && is_digit(&other.key));
            if chord.modifiers == other.modifiers && chord.modifiers.shift && digit_and_symbol {
                notes.push(HotkeyNote {
                    chord: format!("{text} / {other_text}"),
                    reason: "on keyboard layouts where one key types both, the binding naming \
                             the typed symbol runs and the other is shadowed"
                        .to_owned(),
                });
            }
        }
    }
    notes
}

struct TriggerAppScope {
    unrestricted: bool,
    filters: Vec<AppFilter>,
}

/// Informational notes about triggers: behavior worth knowing that is not a
/// risk, so `validate --deny-risks` ignores them.
///
/// A word-boundary trigger needs the character before it, and after an
/// apostrophe (`don't`, `l'été`) also the character before that, to tell a
/// boundary from a word that continues. When `max_buffer_chars` is exactly
/// one longer than the trigger, the trigger expands normally but not right
/// after an apostrophe.
pub fn trigger_notes(config: &Config) -> Vec<TriggerRisk> {
    let buffer = config.settings.max_buffer_chars;
    let mut notes = Vec::new();
    for expansion in config.expansion.iter().filter(|expansion| {
        expansion.is_keyboard_matchable() && expansion.match_mode == MatchMode::WordBoundary
    }) {
        let mut seen = std::collections::HashSet::new();
        for spelling in expansion.effective_triggers() {
            let normalized: String = spelling.nfc().collect();
            let length = normalized.chars().count();
            if length + 1 != buffer || !seen.insert(normalized.clone()) {
                continue;
            }
            notes.push(TriggerRisk {
                reason: format!(
                    "word-boundary matching after an apostrophe needs one more character of \
                     buffer; this trigger does not expand right after one unless \
                     max_buffer_chars is at least {}",
                    length + 2
                ),
                trigger: normalized,
            });
        }
    }
    for expansion in config
        .expansion
        .iter()
        .filter(|expansion| expansion.is_keyboard_matchable() && !expansion.is_regex())
    {
        let mut seen = std::collections::HashSet::new();
        for spelling in std::iter::once(&expansion.trigger).chain(&expansion.aliases) {
            let normalized: String = spelling.nfc().collect();
            if !seen.insert(normalized.clone())
                || !has_per_code_point_backspace_cluster(&normalized)
            {
                continue;
            }
            notes.push(TriggerRisk {
                reason: "contains letters with combining signs that Backspace removes one code \
                         point at a time in some applications (GTK, for example); WayExpand \
                         erases one whole letter per Backspace, so part of the trigger can stay \
                         in front of the expansion there"
                    .to_owned(),
                trigger: normalized,
            });
        }
    }
    notes
}

/// Whether `text` has a multi-code-point grapheme cluster in a script whose
/// Backspace deletes one code point rather than the cluster in Pango (and so
/// GTK): measured for Armenian, Hebrew, Arabic, the Indic scripts, Thai,
/// Lao, Tibetan, Myanmar, Hangul jamo and Khmer. Latin, Greek, Cyrillic and
/// Kana clusters, emoji and flags are deleted whole there, as WayExpand
/// assumes, so they are not reported.
fn has_per_code_point_backspace_cluster(text: &str) -> bool {
    use unicode_segmentation::UnicodeSegmentation;
    text.graphemes(true).any(|cluster| {
        let mut characters = cluster.chars();
        let Some(base) = characters.next() else {
            return false;
        };
        characters.next().is_some()
            && matches!(
                u32::from(base),
                0x0530..=0x058F // Armenian
                    | 0x0590..=0x05FF // Hebrew
                    | 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF // Arabic
                    | 0xFB1D..=0xFB4F // Hebrew presentation forms
                    | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF // Arabic presentation forms
                    | 0x0900..=0x0DFF // Devanagari to Sinhala
                    | 0x0E00..=0x0EFF // Thai, Lao
                    | 0x0F00..=0x0FFF // Tibetan
                    | 0x1000..=0x109F // Myanmar
                    | 0x1100..=0x11FF | 0xA960..=0xA97F | 0xD7B0..=0xD7FF // Hangul jamo
                    | 0x1780..=0x17FF // Khmer
            )
    })
}

/// Triggers likely to expand by accident or to shadow each other.
pub fn trigger_risks(config: &Config) -> Vec<TriggerRisk> {
    let enabled: Vec<_> = config
        .expansion
        .iter()
        .filter(|expansion| expansion.is_keyboard_matchable())
        .collect();
    let mut all_triggers: Vec<(String, usize)> = enabled
        .iter()
        .enumerate()
        .flat_map(|(index, expansion)| {
            expansion
                .effective_triggers()
                .into_iter()
                .map(move |trigger| (trigger.nfc().collect(), index))
        })
        .collect();
    all_triggers.sort_unstable();
    all_triggers.dedup();
    let title_matching_disabled = config.organization.disable_title_matching;
    let app_scopes: Vec<TriggerAppScope> = enabled
        .iter()
        .map(|expansion| {
            let unrestricted = expansion.app_filter.is_empty();
            let filters = expansion
                .app_filter
                .iter()
                .filter_map(|raw| AppFilter::parse(raw))
                .filter(|filter| {
                    !title_matching_disabled || !matches!(filter, AppFilter::TitleContains(_))
                })
                .collect();
            TriggerAppScope {
                unrestricted,
                filters,
            }
        })
        .collect();
    let mut risks = Vec::new();
    let mut emitted_prefix_risks = std::collections::HashSet::new();
    for expansion in &enabled {
        for trigger in std::iter::once(&expansion.trigger).chain(&expansion.aliases) {
            // The matcher canonicalizes triggers to NFC before matching.
            // Apply the ordinary-word and short-trigger diagnostics to the
            // same visible sequence so decomposed accents cannot evade them.
            let normalized: String = trigger.nfc().collect();
            let plain_word = normalized.chars().all(char::is_alphabetic);
            if plain_word && expansion.match_mode == MatchMode::Immediate {
                risks.push(TriggerRisk {
                    trigger: trigger.clone(),
                    reason: "ordinary letters in immediate mode: it fires inside words that \
                             contain it; add a prefix like ';' or use word-boundary mode"
                        .into(),
                });
            } else if normalized.chars().count() <= 2 && plain_word {
                risks.push(TriggerRisk {
                    trigger: trigger.clone(),
                    reason: "very short: likely to collide with ordinary typing".into(),
                });
            }
        }
    }
    // Spellings the rolling buffer cannot hold with their context.
    // Validation refuses a snippet none of whose spellings fit; these are
    // the ones that pass because another spelling is shorter.
    let buffer = config.settings.max_buffer_chars;
    for expansion in enabled.iter().filter(|expansion| !expansion.is_regex()) {
        let mut seen = std::collections::HashSet::new();
        for spelling in expansion.effective_triggers() {
            let normalized: String = spelling.nfc().collect();
            if !seen.insert(normalized.clone()) {
                continue;
            }
            let length = normalized.chars().count();
            // A word-boundary trigger also needs the character before it.
            let word_boundary = expansion.match_mode == MatchMode::WordBoundary;
            let required = length + usize::from(word_boundary);
            let reason = if length > buffer {
                format!(
                    "needs {length} characters but max_buffer_chars is {buffer}, so this \
                     spelling never expands; raise max_buffer_chars to at least {required}"
                )
            } else if required > buffer {
                format!(
                    "fills max_buffer_chars ({buffer}), so the character before it is not \
                     kept and this word-boundary trigger expands only at the start of input; \
                     raise max_buffer_chars to at least {required}"
                )
            } else {
                continue;
            };
            risks.push(TriggerRisk {
                trigger: normalized,
                reason,
            });
        }
    }
    for (short, short_index) in &all_triggers {
        let expansion = enabled[*short_index];
        if expansion.match_mode != MatchMode::Immediate {
            continue;
        }
        let next_index = all_triggers.partition_point(|(candidate, _)| candidate <= short);
        for (longer, longer_index) in &all_triggers[next_index..] {
            if !longer.starts_with(short) {
                break;
            }
            if !app_scopes_may_overlap(&app_scopes[*short_index], &app_scopes[*longer_index]) {
                continue;
            }
            let reason =
                format!("is the start of {longer}, so it waits for the next key before expanding");
            if emitted_prefix_risks.insert((short.clone(), reason.clone())) {
                risks.push(TriggerRisk {
                    trigger: short.clone(),
                    reason,
                });
            }
            break;
        }
    }
    risks
}

fn app_scopes_may_overlap(left: &TriggerAppScope, right: &TriggerAppScope) -> bool {
    if left.unrestricted || right.unrestricted {
        return true;
    }
    if left.filters.is_empty() || right.filters.is_empty() {
        return false;
    }
    left.filters.iter().any(|left| {
        right
            .filters
            .iter()
            .any(|right| app_filters_may_overlap(left, right))
    })
}

fn app_filters_may_overlap(left: &AppFilter, right: &AppFilter) -> bool {
    use AppFilter::*;
    match (left, right) {
        (TitleContains(_), _) | (_, TitleContains(_)) => true,
        (AppIdExact(left), AppIdExact(right)) => left == right,
        (AppIdExact(app_id), AppIdGlob(pattern)) | (AppIdGlob(pattern), AppIdExact(app_id)) => {
            !crate::is_reserved_process_app_id(app_id)
                && crate::engine::matching::app_id_glob_matches(pattern, app_id)
        }
        (AppIdGlob(left), AppIdGlob(right)) => {
            crate::engine::matching::app_id_globs_overlap(left, right)
        }
        (ProcessExecutableExact(left), ProcessExecutableExact(right)) => left == right,
        (ProcessNameExact(left), ProcessNameExact(right)) => left == right,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_risks_report_spellings_the_buffer_cannot_hold_with_context() {
        let config = Config::parse(
            "[settings]\nmax_buffer_chars = 4\n\n\
             [[expansion]]\ntrigger = ':sig'\nmatch_mode = 'word-boundary'\nreplacement = 'x'\n\n\
             [[expansion]]\ntrigger = ';ad'\naliases = [';address']\nreplacement = 'y'\n\n\
             [[expansion]]\ntrigger = ';ab'\nmatch_mode = 'word-boundary'\nreplacement = 'z'\n\n\
             [[expansion]]\ntrigger = 'ab;\u{df}'\npropagate_case = true\nreplacement = 'w'\n",
        )
        .unwrap();
        let risks = trigger_risks(&config);
        let reason = |trigger: &str| {
            risks
                .iter()
                .filter(|risk| risk.trigger == trigger)
                .map(|risk| risk.reason.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        };
        assert!(
            reason(":sig").contains("expands only at the start of input"),
            "{risks:?}"
        );
        assert!(reason(":sig").contains("at least 5"), "{risks:?}");
        assert!(reason(";address").contains("never expands"), "{risks:?}");
        assert!(reason(";address").contains("at least 8"), "{risks:?}");
        assert!(!reason(";ad").contains("max_buffer_chars"), "{risks:?}");
        assert!(!reason(";ab").contains("max_buffer_chars"), "{risks:?}");
        // The uppercase case variant of ab;ß is AB;SS, one character longer.
        assert!(reason("AB;SS").contains("never expands"), "{risks:?}");
        assert!(!reason("ab;\u{df}").contains("never expands"), "{risks:?}");
    }

    /// WE-NEW-005: the recommended size already includes the character a
    /// word-boundary trigger needs before it, so following it once is enough.
    #[test]
    fn buffer_recommendations_include_word_boundary_context() {
        let config = Config::parse(
            "[settings]\nmax_buffer_chars = 4\n\n\
             [[expansion]]\ntrigger = ';a'\naliases = [';address']\n\
             match_mode = 'word-boundary'\nreplacement = 'x'\n",
        )
        .unwrap();
        let risks = trigger_risks(&config);
        let address = risks
            .iter()
            .find(|risk| risk.trigger == ";address")
            .expect("a risk for ;address");
        assert!(address.reason.contains("at least 9"), "{risks:?}");

        let fixed = Config::parse(
            "[settings]\nmax_buffer_chars = 9\n\n\
             [[expansion]]\ntrigger = ';a'\naliases = [';address']\n\
             match_mode = 'word-boundary'\nreplacement = 'x'\n",
        )
        .unwrap();
        assert!(
            !trigger_risks(&fixed)
                .iter()
                .any(|risk| risk.reason.contains("max_buffer_chars")),
            "{:?}",
            trigger_risks(&fixed)
        );
    }

    #[test]
    fn triggers_with_per_code_point_backspace_clusters_get_a_note() {
        let config = |trigger: &str| {
            Config::parse(&format!(
                "[[expansion]]\ntrigger = '{trigger}'\nreplacement = 'x'\n"
            ))
            .unwrap()
        };
        let noted = |trigger: &str| {
            trigger_notes(&config(trigger))
                .iter()
                .any(|note| note.reason.contains("one code point at a time"))
        };
        // Devanagari, Thai and Arabic with a sign: one cluster, but Pango's
        // Backspace removes one code point.
        assert!(noted(";\u{915}\u{93f}"));
        assert!(noted(";\u{e01}\u{e33}"));
        assert!(noted(";\u{628}\u{64e}"));
        // Deleted whole there: Latin with an accent (decomposed or not),
        // emoji sequences, flags, plain letters of the same scripts.
        assert!(!noted(";cafe\u{301}"));
        assert!(!noted(";\u{1f44d}\u{1f3fd}"));
        assert!(!noted(";\u{1f1e9}\u{1f1ea}"));
        assert!(!noted(";\u{915}"));
        assert!(!noted(";\u{628}"));
        assert!(!noted(";plain"));
        // A note, not a risk: `validate --deny-risks` ignores it.
        assert!(trigger_risks(&config(";\u{915}\u{93f}"))
            .iter()
            .all(|risk| !risk.reason.contains("one code point")));
    }

    /// WE-1225-05: a buffer exactly one longer than a word-boundary trigger
    /// gets a note (not a risk) about apostrophes.
    #[test]
    fn apostrophe_context_is_an_informational_note() {
        let config = |buffer: usize, mode: &str| {
            Config::parse(&format!(
                "[settings]\nmax_buffer_chars = {buffer}\n\n\
                 [[expansion]]\ntrigger = 'bar'\nmatch_mode = '{mode}'\nreplacement = 'x'\n"
            ))
            .unwrap()
        };
        let notes = trigger_notes(&config(4, "word-boundary"));
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0].trigger, "bar");
        assert!(notes[0].reason.contains("at least 5"), "{notes:?}");
        assert!(
            !trigger_risks(&config(4, "word-boundary"))
                .iter()
                .any(|risk| risk.reason.contains("apostrophe")),
            "the note is not a risk"
        );
        assert!(trigger_notes(&config(5, "word-boundary")).is_empty());
        assert!(trigger_notes(&config(3, "word-boundary")).is_empty());
        assert!(trigger_notes(&config(4, "immediate")).is_empty());
    }

    #[test]
    fn trigger_prefix_risks_ignore_disjoint_exact_app_scopes() {
        let disjoint = Config::parse(
            "[[expansion]]\ntrigger = ':mail'\nreplacement = 'short'\napp_filter = ['app_id_exact:org.example.mail']\n\n\
             [[expansion]]\ntrigger = ':mail-signature'\nreplacement = 'long'\napp_filter = ['app_id_exact:org.example.editor']\n",
        )
        .unwrap();
        assert!(trigger_risks(&disjoint).is_empty());

        let overlapping = Config::parse(
            "[[expansion]]\ntrigger = ':mail'\nreplacement = 'short'\napp_filter = ['app_id_glob:org.example.*']\n\n\
             [[expansion]]\ntrigger = ':mail-signature'\nreplacement = 'long'\napp_filter = ['app_id_exact:org.example.editor']\n",
        )
        .unwrap();
        assert!(trigger_risks(&overlapping)
            .iter()
            .any(|risk| risk.trigger == ":mail" && risk.reason.contains(":mail-signature")));
    }

    #[test]
    fn trigger_prefix_risks_ignore_title_scopes_disabled_by_policy() {
        let config = Config::parse(concat!(
            "[organization]\ndisable_title_matching = true\n\n",
            "[[expansion]]\ntrigger = ':mail'\nreplacement = 'short'\n",
            "app_filter = ['title_contains:mail']\n\n",
            "[[expansion]]\ntrigger = ':mail-signature'\nreplacement = 'long'\n",
            "app_filter = ['title_contains:mail']\n",
        ))
        .unwrap();
        assert!(trigger_risks(&config).is_empty());
    }

    #[test]
    fn duplicate_content_reports_only_identical_static_enabled_snippets() {
        let config = Config::parse(
            "[[expansion]]\ntrigger = ':one'\nreplacement = 'same text'\n\n\
             [[expansion]]\ntrigger = ':two'\nreplacement = 'same text'\n\n\
             [[expansion]]\ntrigger = ':dynamic'\nreplacement = 'same {{local_date}}'\n\n\
             [[expansion]]\ntrigger = ':disabled'\nreplacement = 'same text'\nenabled = false\n\n\
             [[expansion]]\ntrigger = ':command'\nreplacement = 'same text'\ncommand = { program = '/usr/bin/printf', args = ['dynamic'] }\n",
        )
        .unwrap();
        assert_eq!(
            duplicate_static_content(&config),
            vec![vec![":one".to_owned(), ":two".to_owned()]]
        );
    }

    #[test]
    fn trigger_prefix_risks_use_canonical_effective_triggers() {
        let config = Config::parse(&format!(
            "[[expansion]]\ntrigger = ':e{}'\nreplacement = 'short'\n\n\
             [[expansion]]\ntrigger = ':éx'\nreplacement = 'long'\n",
            '\u{301}'
        ))
        .unwrap();
        assert!(trigger_risks(&config)
            .iter()
            .any(|risk| risk.trigger == ":é" && risk.reason.contains(":éx")));
    }

    #[test]
    fn word_and_short_trigger_risks_use_nfc_normalization() {
        let config = Config::parse(&format!(
            "[[expansion]]\ntrigger = 'cafe{}'\nreplacement = 'word'\n\n\
             [[expansion]]\ntrigger = 'e{}'\nreplacement = 'short'\nmatch_mode = 'word-boundary'\n",
            '\u{301}', '\u{301}'
        ))
        .unwrap();
        let risks = trigger_risks(&config);
        assert!(risks.iter().any(|risk| {
            risk.trigger == format!("cafe{}", '\u{301}')
                && risk.reason.contains("ordinary letters in immediate mode")
        }));
        assert!(risks.iter().any(|risk| {
            risk.trigger == format!("e{}", '\u{301}') && risk.reason.contains("very short")
        }));
    }

    #[test]
    fn merging_usage_deltas_preserves_counters_and_last_use() {
        let event = |timestamp| UsageEvent {
            snippet_id: "example".into(),
            typed_chars: 2,
            inserted_chars: 5,
            unix_timestamp: timestamp,
        };
        let mut saved = UsageStats::default();
        saved.record(&event(1_700_000_000));
        let mut delta = UsageStats::default();
        delta.record(&event(1_700_000_001));
        delta.record(&event(1_700_000_002));

        saved.merge(&delta);

        let usage = &saved.snippets["example"];
        assert_eq!(usage.count, 3);
        assert_eq!(usage.chars_typed, 6);
        assert_eq!(usage.chars_inserted, 15);
        assert_eq!(usage.last_used, 1_700_000_002);
        assert_eq!(saved.daily.values().copied().sum::<u64>(), 3);
    }

    #[test]
    fn batch_eviction_partitions_oldest_entries_and_breaks_ties_by_id() {
        let mut stats = UsageStats::default();
        for index in 0..(MAX_SNIPPET_ENTRIES + 4) {
            let last_used = if index < 6 { 0 } else { index as u64 };
            stats.snippets.insert(
                format!("snippet-{index:05}"),
                SnippetUsage {
                    last_used,
                    ..SnippetUsage::default()
                },
            );
        }

        stats.enforce_limits();

        assert_eq!(stats.snippets.len(), MAX_SNIPPET_ENTRIES);
        for index in 0..4 {
            assert!(!stats.snippets.contains_key(&format!("snippet-{index:05}")));
        }
        for index in 4..6 {
            assert!(stats.snippets.contains_key(&format!("snippet-{index:05}")));
        }
    }
}
