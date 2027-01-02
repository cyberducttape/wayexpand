//! `wayexpand sync`: optional Git synchronization of the snippet library.
//!
//! The configuration directory becomes a Git repository that tracks only the
//! portable library (`expansions.toml` and `snippets.d/*.toml`); portal
//! tokens, usage statistics, GUI preferences, and broker configuration are
//! never committed. Any Git remote works, or none. Nothing runs
//! automatically: each sync validates the local library, commits it, rebases
//! onto the remote, re-validates, and only then pushes. A merge that would
//! leave an invalid library is rolled back to the local version.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::fd::AsRawFd,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use wayexpand_core::Config;
use wayexpand_process_supervisor::{configure_process_group, ChildSupervisor};

/// Track only the library; everything else in the directory stays local.
const GITIGNORE: &str = "\
# Managed by `wayexpand sync`: only the snippet library is synchronized.
*
!.gitignore
!expansions.toml
!snippets.d/
!snippets.d/*.toml
";
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_GIT_OUTPUT_BYTES: usize = 1024 * 1024;
const SYNC_LOCK_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
pub(crate) struct GitResourceLimits {
    pub timeout: Duration,
    pub max_file_size: u64,
    pub cpu_seconds: u64,
}

/// Serialize the complete sync transaction, not just individual Git
/// commands. Git's index lock does not cover fetch/rebase/validation/reset as
/// one unit, so two callers could otherwise interleave and publish the wrong
/// repository state.
struct SyncLock(File);

impl SyncLock {
    fn acquire(directory: &Path) -> Result<Self> {
        let path = directory.join(".wayexpand-sync.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("could not open sync lock {}", path.display()))?;
        let metadata = file.metadata()?;
        if !metadata.file_type().is_file()
            || metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.nlink() != 1
        {
            bail!("sync lock has an unsafe type, owner, or link count");
        }
        // Tighten permissions through the already-verified descriptor rather
        // than chmod'ing a path that could be swapped for a symlink.
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
            bail!("sync lock permissions could not be made private");
        }
        let deadline = Instant::now() + SYNC_LOCK_TIMEOUT;
        loop {
            // SAFETY: flock only operates on this owned lock descriptor.
            let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if result == 0 {
                return Ok(Self(file));
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::WouldBlock {
                return Err(error).context("could not acquire sync lock");
            }
            if Instant::now() >= deadline {
                bail!(
                    "another WayExpand synchronization is already running in {}",
                    directory.display()
                );
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for SyncLock {
    fn drop(&mut self) {
        // Closing the descriptor also releases the lock; explicitly unlocking
        // makes the ownership contract clear and keeps the operation harmless
        // if the implementation later retains the file for diagnostics.
        // SAFETY: the descriptor belongs to this lock instance.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SyncReport {
    pub(crate) directory: PathBuf,
    pub(crate) committed: bool,
    pub(crate) pulled: bool,
    pub(crate) pushed: bool,
    /// The local branch gained commits while this sync ran. They were not
    /// validated and not pushed; the next sync takes them.
    pub(crate) newer_local_commits: bool,
    /// The branch's upstream was recorded in the Git configuration. Only a
    /// convenience for using Git by hand; a failure does not undo the push.
    pub(crate) upstream_recorded: bool,
    pub(crate) remote: Option<String>,
}

/// Variables that point git at a repository, index, object store, or
/// configuration other than the one `-C` names (`git rev-parse
/// --local-env-vars`). Git exports several of them while it runs hooks, so
/// a sync started from a hook, or from a shell with `GIT_DIR` set, would
/// otherwise commit and push in that other repository.
const GIT_LOCAL_ENVIRONMENT: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// `git -C directory args...` that can only act on `directory`'s
/// repository and never prompts on the terminal.
fn git_command(directory: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    for variable in GIT_LOCAL_ENVIRONMENT {
        command.env_remove(variable);
    }
    command
        .arg("-C")
        .arg(directory)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        // `git replace` changes what listings show, not what is pushed.
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        // So do grafts (`.git/info/grafts`). Any path that cannot exist turns
        // them off, without the deprecation notice an empty file would print.
        .env("GIT_GRAFT_FILE", "/dev/null/none");
    command
}

fn git(directory: &Path, args: &[&str]) -> Result<Output> {
    git_with_config(directory, args, false, None, None, false)
}

/// Run Git without system or global config. Repository intake must not execute
/// user configured clean/smudge filters while checking out untrusted content.
pub(crate) fn git_library_output(directory: &Path, args: &[&str]) -> Result<Output> {
    git_with_config(directory, args, true, None, None, false)
}

pub(crate) fn git_library_output_bounded(
    directory: &Path,
    args: &[&str],
    stdin: Option<Vec<u8>>,
    limits: GitResourceLimits,
) -> Result<Output> {
    git_with_config(directory, args, true, stdin, Some(limits), false)
}

pub(crate) fn git_library_output_bounded_no_lazy_fetch(
    directory: &Path,
    args: &[&str],
    stdin: Option<Vec<u8>>,
    limits: GitResourceLimits,
) -> Result<Output> {
    git_with_config(directory, args, true, stdin, Some(limits), true)
}

pub(crate) fn git_library_ok(directory: &Path, args: &[&str]) -> Result<String> {
    let output = git_library_output(directory, args)?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            redact_git_diagnostic(&args.join(" ")),
            redact_git_diagnostic(String::from_utf8_lossy(&output.stderr).trim())
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn git_with_config(
    directory: &Path,
    args: &[&str],
    isolated_config: bool,
    stdin: Option<Vec<u8>>,
    limits: Option<GitResourceLimits>,
    no_lazy_fetch: bool,
) -> Result<Output> {
    let mut stdout = Vec::new();
    let (status, stderr) = run_git(
        directory,
        args,
        stdin,
        isolated_config,
        limits,
        no_lazy_fetch,
        &[],
        &mut |chunk| {
            stdout.extend_from_slice(chunk);
            if stdout.len() > MAX_GIT_OUTPUT_BYTES {
                bail!("git output exceeded the safety limit");
            }
            Ok(())
        },
    )?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Run git, handing its stdout to `on_stdout` as it arrives (so a listing
/// can be checked without holding all of it) and optionally feeding it
/// `stdin`. stderr is diagnostic only and is capped and returned.
#[allow(clippy::too_many_arguments)]
fn run_git(
    directory: &Path,
    args: &[&str],
    stdin: Option<Vec<u8>>,
    isolated_config: bool,
    limits: Option<GitResourceLimits>,
    no_lazy_fetch: bool,
    extra_config: &[(String, String)],
    on_stdout: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    let mut command = git_command(directory, args);
    if isolated_config {
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            // No automatic gc or maintenance: git runs them detached after
            // a fetch, beyond the process-group kill and the resource limits,
            // and their repacks delete packs while intake measures them.
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "gc.auto")
            .env("GIT_CONFIG_VALUE_0", "0")
            .env("GIT_CONFIG_KEY_1", "maintenance.auto")
            .env("GIT_CONFIG_VALUE_1", "false")
            .env_remove("GIT_SSH")
            .env_remove("GIT_SSH_COMMAND")
            .env_remove("GIT_ASKPASS")
            .env_remove("SSH_ASKPASS");
    } else {
        configure_library_git(&mut command, extra_config);
    }
    if no_lazy_fetch {
        command.env("GIT_NO_LAZY_FETCH", "1");
    }
    configure_process_group(&mut command);
    if let Some(limits) = limits {
        use std::os::unix::process::CommandExt;
        // The file-size ceiling caps Git packfiles and checked-out regular
        // files. CPU and wall-clock limits bound object decompression work.
        unsafe {
            command.pre_exec(move || {
                let file_size = libc::rlimit {
                    rlim_cur: limits.max_file_size as libc::rlim_t,
                    rlim_max: limits.max_file_size as libc::rlim_t,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &file_size) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let cpu = libc::rlimit {
                    rlim_cur: limits.cpu_seconds as libc::rlim_t,
                    rlim_max: limits.cpu_seconds as libc::rlim_t,
                };
                if libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = command
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not run git; is it installed?")?;
    let mut stdout = child.stdout.take().context("git stdout was not captured")?;
    let mut stderr = child.stderr.take().context("git stderr was not captured")?;
    let mut stdin_pipe = child.stdin.take();
    let mut supervisor = ChildSupervisor::new(child);
    if let Err(error) = set_nonblocking(&stdout)
        .and_then(|_| set_nonblocking(&stderr))
        .and_then(|_| {
            if let Some(pipe) = stdin_pipe.as_ref() {
                set_nonblocking(pipe)?;
            }
            Ok(())
        })
    {
        supervisor.kill_group();
        let _ = supervisor.reap();
        return Err(error);
    }
    let mut stdin_offset = 0;
    let mut git_input = GitInput {
        pipe: &mut stdin_pipe,
        bytes: stdin.as_deref(),
        offset: &mut stdin_offset,
    };
    let result = supervise_git(
        &mut supervisor,
        &mut stdout,
        &mut stderr,
        &mut git_input,
        args,
        limits.map_or(GIT_TIMEOUT, |limits| limits.timeout),
        on_stdout,
    );
    if result.is_err() {
        supervisor.kill_group();
        let _ = supervisor.reap();
    }
    result
}

/// The user's own library keeps their identity, credentials and remotes, but
/// sync's automatic commits, fetches and rebases run no hooks: a global
/// `core.hooksPath` must not act on them unasked. (The fetched tree is checked
/// first and can hold only plain snippet files, so it cannot bring a
/// `.gitattributes` filter.) `extra` is passed the same way, through the
/// environment: a remote's address can hold a password, which the argument
/// list would show to every user of the machine.
fn configure_library_git(command: &mut Command, extra: &[(String, String)]) {
    let fixed = [
        ("core.hooksPath", "/dev/null"),
        // The listing of outgoing files is parsed for a safety decision: no
        // signature text in it, and the first commit's files too.
        ("log.showSignature", "false"),
        ("log.showRoot", "true"),
    ];
    let pairs = fixed
        .into_iter()
        .chain(extra.iter().map(|(key, value)| (&**key, &**value)));
    let mut count = 0;
    for (key, value) in pairs {
        command
            .env(format!("GIT_CONFIG_KEY_{count}"), key)
            .env(format!("GIT_CONFIG_VALUE_{count}"), value);
        count += 1;
    }
    command.env("GIT_CONFIG_COUNT", count.to_string());
}

struct GitInput<'a> {
    pipe: &'a mut Option<ChildStdin>,
    bytes: Option<&'a [u8]>,
    offset: &'a mut usize,
}

fn supervise_git(
    supervisor: &mut ChildSupervisor,
    stdout: &mut std::process::ChildStdout,
    stderr: &mut std::process::ChildStderr,
    stdin: &mut GitInput<'_>,
    args: &[&str],
    timeout: Duration,
    on_stdout: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    let mut stderr_bytes = Vec::new();
    let mut drain = |stdout: &mut std::process::ChildStdout,
                     stderr: &mut std::process::ChildStderr,
                     stderr_bytes: &mut Vec<u8>|
     -> Result<(bool, bool)> {
        let stdout_eof = drain_git_output(stdout, &mut *on_stdout)?;
        let stderr_eof = drain_git_output(stderr, &mut |chunk| {
            stderr_bytes.extend_from_slice(chunk);
            if stderr_bytes.len() > MAX_GIT_OUTPUT_BYTES {
                bail!("git output exceeded the safety limit");
            }
            Ok(())
        })?;
        Ok((stdout_eof, stderr_eof))
    };
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(input) = stdin.bytes {
            write_git_input(stdin.pipe, input, stdin.offset)?;
        }
        let (stdout_eof, stderr_eof) = drain(stdout, stderr, &mut stderr_bytes)?;
        match supervisor.has_exited() {
            Ok(true) => {
                supervisor.kill_group();
                let status = supervisor.reap().context("could not reap git")?;
                let drain_deadline = Instant::now() + Duration::from_millis(100);
                let mut stdout_eof = stdout_eof;
                let mut stderr_eof = stderr_eof;
                while !(stdout_eof && stderr_eof) && Instant::now() < drain_deadline {
                    (stdout_eof, stderr_eof) = drain(stdout, stderr, &mut stderr_bytes)?;
                    if !(stdout_eof && stderr_eof) {
                        thread::sleep(Duration::from_millis(5));
                    }
                }
                // Callers parse stdout (tree listings, outgoing paths) for
                // safety decisions, so a truncated listing must fail closed.
                // stderr is diagnostic only and may legitimately stay open in
                // a persistent SSH control master outside git's group.
                if !stdout_eof {
                    bail!(
                        "git {} output did not complete",
                        redact_git_diagnostic(&args.join(" "))
                    );
                }
                return Ok((status, stderr_bytes));
            }
            Ok(false) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Ok(false) | Err(_) => bail!(
                "git {} timed out or could not be monitored",
                redact_git_diagnostic(&args.join(" "))
            ),
        }
    }
}

/// Write only a bounded amount of Git stdin per supervision turn. The pipe is
/// nonblocking, so a Git child that stops reading cannot pin sync past its
/// deadline, and no writer thread needs an unbounded join during cleanup.
fn write_git_input(pipe: &mut Option<ChildStdin>, input: &[u8], offset: &mut usize) -> Result<()> {
    const WRITES_PER_TURN: usize = 64;
    for _ in 0..WRITES_PER_TURN {
        if *offset >= input.len() {
            pipe.take();
            return Ok(());
        }
        let Some(result) = pipe
            .as_mut()
            .map(|stdin| std::io::Write::write(stdin, &input[*offset..]))
        else {
            return Ok(());
        };
        match result {
            Ok(0) => {
                pipe.take();
                return Ok(());
            }
            Ok(written) => *offset += written,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {
                pipe.take();
                return Ok(());
            }
            Err(error) => return Err(error).context("could not write git stdin"),
        }
    }
    if *offset >= input.len() {
        pipe.take();
    }
    Ok(())
}

/// Bounds for a NUL-separated Git listing, read record by record.
#[derive(Clone, Copy)]
struct RecordLimits {
    records: usize,
    record_bytes: usize,
}

/// One record per library file: the primary configuration, `.gitignore`, and
/// at most one `snippets.d` layer per snippet the configuration model allows.
const MAX_LIBRARY_FILES: usize = wayexpand_core::limits::MAX_EXPANSIONS + 2;
/// A path up to PATH_MAX plus an `ls-tree` header (mode, type, and a SHA-256
/// object name).
const MAX_GIT_RECORD_BYTES: usize = 4096 + 128;
const LIBRARY_LISTING: RecordLimits = RecordLimits {
    records: MAX_LIBRARY_FILES,
    record_bytes: MAX_GIT_RECORD_BYTES,
};
/// Outgoing history repeats paths once per commit that touches them (and
/// `status` may list files outside the library), so these are bounded far
/// more loosely; only the distinct foreign paths are kept.
/// Foreign paths named in a refusal; the first few are enough to act on.
const MAX_REPORTED_FOREIGN_PATHS: usize = 32;
const OUTGOING_HISTORY_LISTING: RecordLimits = RecordLimits {
    records: 4_000_000,
    record_bytes: MAX_GIT_RECORD_BYTES,
};

/// Run a git command whose stdout is NUL-terminated records (`-z`) and hand
/// each record to `on_record` as it is read, so a large library is never
/// held, or refused, as one block of output. Exceeding `limits` fails
/// closed, as does a failed command or a record that is not UTF-8.
fn git_records(
    directory: &Path,
    args: &[&str],
    stdin: Option<Vec<u8>>,
    limits: RecordLimits,
    mut on_record: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let mut pending = Vec::new();
    let mut records = 0_usize;
    let too_long = || {
        anyhow::anyhow!(
            "git reported a path longer than {} bytes",
            limits.record_bytes
        )
    };
    let mut accept = |record: &[u8]| -> Result<()> {
        if record.len() > limits.record_bytes {
            return Err(too_long());
        }
        records += 1;
        if records > limits.records {
            bail!(
                "git {} listed more than {} entries (a snippet library has at most {} files)",
                redact_git_diagnostic(&args.join(" ")),
                limits.records,
                MAX_LIBRARY_FILES
            );
        }
        on_record(std::str::from_utf8(record).context("git reported a non-UTF-8 path")?)
    };
    let (status, stderr) = run_git(
        directory,
        args,
        stdin,
        false,
        None,
        false,
        &[],
        &mut |chunk| {
            let mut rest = chunk;
            while let Some(end) = rest.iter().position(|&byte| byte == 0) {
                if pending.is_empty() {
                    accept(&rest[..end])?;
                } else {
                    pending.extend_from_slice(&rest[..end]);
                    accept(&pending)?;
                    pending.clear();
                }
                rest = &rest[end + 1..];
            }
            pending.extend_from_slice(rest);
            if pending.len() > limits.record_bytes {
                return Err(too_long());
            }
            Ok(())
        },
    )?;
    if !status.success() {
        bail!(
            "git {} failed: {}",
            redact_git_diagnostic(&args.join(" ")),
            redact_git_diagnostic(String::from_utf8_lossy(&stderr).trim())
        );
    }
    // `-z` terminates every record, so anything left is a truncated one.
    if !pending.is_empty() {
        bail!(
            "git {} output ended inside an entry",
            redact_git_diagnostic(&args.join(" "))
        );
    }
    Ok(())
}

fn set_nonblocking<R: AsRawFd>(stream: &R) -> Result<()> {
    let fd = stream.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        bail!(
            "could not make git output nonblocking: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

fn drain_git_output<R: Read>(
    reader: &mut R,
    output: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<bool> {
    let mut buffer = [0_u8; 8192];
    for _ in 0..64 {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(true),
            Ok(count) => output(&buffer[..count])?,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(false)
}

#[cfg(test)]
fn read_git_output<R: Read>(mut reader: R) -> std::io::Result<Vec<u8>> {
    let mut output = Vec::new();
    reader
        .by_ref()
        .take((MAX_GIT_OUTPUT_BYTES + 1) as u64)
        .read_to_end(&mut output)?;
    if output.len() > MAX_GIT_OUTPUT_BYTES {
        return Err(std::io::Error::other(
            "git output exceeded the safety limit",
        ));
    }
    Ok(output)
}

fn git_ok(directory: &Path, args: &[&str]) -> Result<String> {
    checked_stdout(args, git(directory, args)?)
}

fn checked_stdout(args: &[&str], output: Output) -> Result<String> {
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            redact_git_diagnostic(&args.join(" ")),
            redact_git_diagnostic(String::from_utf8_lossy(&output.stderr).trim())
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn validate_library(config_path: &Path) -> Result<()> {
    let primary = library_primary_name(config_path)?;
    if matches!(
        primary,
        ".gitignore" | ".git" | ".wayexpand-sync.lock" | "snippets.d"
    ) {
        bail!("library primary filename conflicts with a reserved library path");
    }
    if !std::fs::symlink_metadata(config_path).is_ok_and(|metadata| metadata.file_type().is_file())
    {
        bail!("library is invalid: primary configuration is not a plain file");
    }
    let directory = config_path
        .parent()
        .context("configuration path has no directory")?;
    let gitignore = directory.join(".gitignore");
    if let Ok(metadata) = std::fs::symlink_metadata(&gitignore) {
        if !metadata.file_type().is_file() {
            bail!("library is invalid: .gitignore is not a plain file");
        }
    }
    let snippets = directory.join("snippets.d");
    if let Ok(metadata) = std::fs::symlink_metadata(&snippets) {
        if !metadata.file_type().is_dir() {
            bail!("library is invalid: snippets.d is not a plain directory");
        }
    }
    for file in Config::layer_files(directory)
        .map_err(|error| anyhow::anyhow!("library is invalid: {}", error.safe_summary()))?
    {
        if !std::fs::symlink_metadata(&file).is_ok_and(|metadata| metadata.file_type().is_file()) {
            bail!(
                "library is invalid: {} is not a plain file; sync tracks only regular snippet files",
                file.display()
            );
        }
    }
    // Validate only after rejecting symlinks for every path Git may stage;
    // the regular fleet loader intentionally follows layer symlinks.
    Config::validate_library_files(config_path)
        .map_err(|error| anyhow::anyhow!("library is invalid: {}", error.safe_summary()))?;
    Ok(())
}

/// Synchronized libraries are static by default. Commands and hotkeys are
/// executable policy, not ordinary snippet data, so a remote repository must
/// not be able to introduce them without an explicit local approval.
fn validate_library_executable_policy(config_path: &Path, allow_executable: bool) -> Result<()> {
    if allow_executable {
        return Ok(());
    }
    let primary = Config::load_read_only(config_path)
        .map_err(|error| {
            anyhow::anyhow!("could not inspect synced library: {}", error.safe_summary())
        })?
        .config;
    reject_executable_content(config_path, &primary)?;
    let directory = config_path
        .parent()
        .context("configuration path has no directory")?;
    for file in Config::layer_files(directory).map_err(|error| {
        anyhow::anyhow!("could not inspect synced layers: {}", error.safe_summary())
    })? {
        let layer = Config::load_read_only(&file)
            .map_err(|error| {
                anyhow::anyhow!("could not inspect synced layer: {}", error.safe_summary())
            })?
            .config;
        reject_executable_content(&file, &layer)?;
    }
    Ok(())
}

fn reject_executable_content(path: &Path, config: &Config) -> Result<()> {
    if config
        .expansion
        .iter()
        .any(|expansion| expansion.command.is_some())
    {
        bail!(
            "synced library {} contains a command-backed expansion; executable content is disabled by default. Review the revision and retry with --allow-executable --approved-revision <full-commit>",
            path.display(),
        );
    }
    if let Some(hotkey) = config.hotkey.first() {
        bail!(
            "synced library {} contains executable hotkey {:?}; executable content is disabled by default. Review the revision and retry with --allow-executable --approved-revision <full-commit>",
            path.display(),
            hotkey.chord
        );
    }
    Ok(())
}

fn validate_approved_revision(revision: Option<&str>, fetched: &str) -> Result<()> {
    let Some(revision) = revision else {
        bail!(
            "remote executable content requires --approved-revision with the full reviewed commit"
        );
    };
    if !(revision.len() == 40 || revision.len() == 64)
        || !revision.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        bail!("--approved-revision must be a full 40- or 64-character Git object ID");
    }
    if !revision.eq_ignore_ascii_case(fetched) {
        bail!(
            "remote executable content is not the approved revision (fetched {fetched}, approved {revision})"
        );
    }
    Ok(())
}

fn remote(directory: &Path) -> Result<Option<String>> {
    // `origin` is the explicitly configured synchronization remote.  Picking
    // the first entry from `git remote` makes a repository with a backup or
    // mirror remote sync unpredictably.
    let output = git(directory, &["remote", "get-url", "origin"])?;
    if output.status.success() {
        return Ok(Some(redact_remote_url(
            String::from_utf8_lossy(&output.stdout).trim(),
        )));
    }
    Ok(None)
}

/// Remove URL credentials before a remote is included in status or JSON.
fn redact_remote_url(value: &str) -> String {
    let Some((scheme, remainder)) = value.split_once("://") else {
        return value.to_owned();
    };
    let authority_end = remainder.find(['/', '?', '#']).unwrap_or(remainder.len());
    let authority = &remainder[..authority_end];
    let safe_authority = authority
        .rfind('@')
        .map_or(authority, |at| &authority[at + 1..]);
    let tail = &remainder[authority_end..];
    let mut result = format!("{scheme}://{safe_authority}");
    if let Some((query, fragment)) = tail.split_once('#') {
        result.push_str(&redact_query(query));
        if !fragment.is_empty() {
            result.push_str("#[REDACTED]");
        }
    } else {
        result.push_str(&redact_query(tail));
    }
    result
}

fn redact_query(tail: &str) -> String {
    let Some((path, query)) = tail.split_once('?') else {
        return tail.to_owned();
    };
    if query.is_empty() {
        tail.to_owned()
    } else {
        format!("{path}?[REDACTED]")
    }
}

fn redact_git_diagnostic(value: &str) -> String {
    value
        .split_inclusive(char::is_whitespace)
        .map(|part| {
            let Some(scheme_marker) = part.find("://") else {
                return part.to_owned();
            };
            // Step past the whole delimiter: localized Git messages quote
            // URLs with multi-byte characters such as `»`.
            let scheme_start = part[..scheme_marker]
                .char_indices()
                .rfind(|&(_, character)| {
                    !character.is_ascii_alphanumeric()
                        && character != '+'
                        && character != '-'
                        && character != '.'
                })
                .map_or(0, |(index, character)| index + character.len_utf8());
            let (url, suffix) = part.split_at(part.trim_end_matches(char::is_whitespace).len());
            let (url, trailing) =
                url.split_at(url.trim_end_matches([',', ';', ')', ']', '\'']).len());
            format!(
                "{}{}{}{}",
                &part[..scheme_start],
                redact_remote_url(&url[scheme_start..]),
                trailing,
                suffix
            )
        })
        .collect()
}

pub(crate) fn redact_library_diagnostic(value: &str) -> String {
    redact_git_diagnostic(value)
}

/// Interpret `git ls-remote --exit-code`: 0 lists the branch and 2 means
/// the remote has no such branch. Anything else (authentication, DNS, an
/// unreachable host) is a failure, not an empty remote, and must not lead
/// sync to skip fetching and verifying the remote before pushing.
fn remote_branch_listed(listing: &Output) -> Result<bool> {
    match listing.status.code() {
        Some(0) => Ok(true),
        Some(2) => Ok(false),
        _ => bail!(
            "could not query the origin remote: {}",
            redact_git_diagnostic(String::from_utf8_lossy(&listing.stderr).trim())
        ),
    }
}

/// The addresses one sync talks to, resolved once at its start.
///
/// Git reads `origin` from one address and may publish to others
/// (`remote.origin.pushurl`, `pushInsteadOf`), and looks both up again for
/// every command. What is checked is the history the *publishing* address does
/// not have yet, so each address is pinned under a private remote name for the
/// whole run, and a repository that publishes elsewhere than it reads is
/// checked there as well.
struct SyncTarget {
    config: Vec<(String, String)>,
    /// Whether `origin` publishes to another address than it reads from.
    split: bool,
    /// The publishing address, without credentials.
    shown: String,
}

const PINNED_FETCH: &str = "wayexpand-sync-fetch";
const PINNED_PUSH: &str = "wayexpand-sync-push";

impl SyncTarget {
    fn pin(directory: &Path) -> Result<Self> {
        let fetch = git_ok(directory, &["remote", "get-url", "origin"])?;
        let push = git_ok(
            directory,
            &["remote", "get-url", "--push", "--all", "origin"],
        )?;
        let mut push = push.lines();
        let (Some(push), None) = (push.next(), push.next()) else {
            bail!(
                "origin publishes to more than one address, so the sync could succeed for only \
                 some of them; nothing was changed. Keep one push address (see \
                 `git remote get-url --push --all origin` in {})",
                directory.display()
            );
        };
        let mut config = Vec::new();
        for (name, url) in [(PINNED_FETCH, fetch.as_str()), (PINNED_PUSH, push)] {
            config.push((format!("remote.{name}.url"), url.to_owned()));
            config.push((format!("remote.{name}.pushurl"), url.to_owned()));
            // `get-url` has applied the user's rewrite rules already. A rule
            // matching the whole address is the longest and wins, so this
            // keeps another one from rewriting the result again.
            config.push((format!("url.{url}.insteadOf"), url.to_owned()));
            for option in ["proxy", "proxyAuthMethod", "uploadpack", "receivepack"] {
                let value = git(
                    directory,
                    &["config", "--get", &format!("remote.origin.{option}")],
                )?;
                if value.status.success() {
                    config.push((
                        format!("remote.{name}.{option}"),
                        String::from_utf8_lossy(&value.stdout).trim().to_owned(),
                    ));
                }
            }
        }
        let target = Self {
            split: fetch != push,
            shown: redact_remote_url(push),
            config,
        };
        // Confirm Git really uses these addresses and no others: an older Git
        // ignores configuration from the environment, and the repository may
        // define a remote of the same name.
        let listed = target.git_ok(directory, &["remote", "-v"])?;
        for (name, url) in [(PINNED_FETCH, fetch.as_str()), (PINNED_PUSH, push)] {
            let mut found: Vec<&str> = listed
                .lines()
                .filter_map(|line| line.strip_prefix(name)?.strip_prefix('\t'))
                .collect();
            found.sort_unstable();
            if found != [format!("{url} (fetch)"), format!("{url} (push)")] {
                bail!(
                    "could not fix the address of the origin remote for this sync; nothing was \
                     changed (Git 2.31 or newer is required)"
                );
            }
        }
        Ok(target)
    }

    fn git(&self, directory: &Path, args: &[&str]) -> Result<Output> {
        let mut stdout = Vec::new();
        let (status, stderr) = run_git(
            directory,
            args,
            None,
            false,
            None,
            false,
            &self.config,
            &mut |chunk| {
                stdout.extend_from_slice(chunk);
                if stdout.len() > MAX_GIT_OUTPUT_BYTES {
                    bail!("git output exceeded the safety limit");
                }
                Ok(())
            },
        )?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    fn git_ok(&self, directory: &Path, args: &[&str]) -> Result<String> {
        checked_stdout(args, self.git(directory, args)?)
    }

    /// The commit `branch` is at on the remote, if it is there.
    fn tip(&self, directory: &Path, remote: &str, branch: &str) -> Result<Option<String>> {
        // The full name: a bare one also matches `team/main`.
        let listing = self.git(directory, &["ls-remote", "--exit-code", remote, branch])?;
        if !remote_branch_listed(&listing)? {
            return Ok(None);
        }
        Ok(String::from_utf8_lossy(&listing.stdout)
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find(|(_, name)| *name == branch)
            .map(|(id, _)| id.to_owned()))
    }
}

/// Make the configuration directory a library repository.
pub(crate) fn init(config_path: &Path, remote_url: Option<&str>) -> Result<PathBuf> {
    let directory = config_path
        .parent()
        .context("configuration path has no directory")?
        .to_path_buf();
    let _lock = SyncLock::acquire(&directory)?;
    validate_library(config_path)?;
    if !directory.join(".git").exists() {
        git_ok(&directory, &["init", "--quiet"])?;
    }
    secure_library_repository(&directory)?;
    let gitignore = directory.join(".gitignore");
    if !gitignore.exists() {
        std::fs::write(&gitignore, GITIGNORE).context("could not write .gitignore")?;
    }
    if let Some(url) = remote_url {
        if remote(&directory)?.is_some() {
            git_ok(&directory, &["remote", "set-url", "origin", url])?;
        } else {
            git_ok(&directory, &["remote", "add", "origin", url])?;
        }
    }
    commit_library(
        &directory,
        library_primary_name(config_path)?,
        "Track WayExpand snippet library",
    )?;
    Ok(directory)
}

/// Keep the library and its Git history readable only by the user.
///
/// Under the usual 022 umask Git stores every committed snippet, including
/// deleted ones, as world-readable objects in world-traversable directories,
/// which would undo the configuration file's 0600 mode. Make the library
/// directory 0700, strip group and other access from everything already in
/// `.git`, and set `core.sharedRepository=0600` so Git creates later files
/// privately regardless of the umask. Runs on every sync so repositories
/// created before this check are repaired too.
fn secure_library_repository(directory: &Path) -> Result<()> {
    // A library kept directly in the home directory still gets a private
    // `.git`, but changing the home directory's own mode is not ours to do.
    if !is_home_directory(directory) {
        restrict_to_owner(directory)?;
    }
    let git_dir = directory.join(".git");
    match std::fs::symlink_metadata(&git_dir) {
        Ok(metadata) if metadata.is_dir() => {
            git_ok(directory, &["config", "core.sharedRepository", "0600"])?;
            restrict_tree_to_owner(&git_dir)
        }
        // A `.git` file (linked worktree) or symlink points elsewhere; the
        // repository it names is not created or owned by sync.
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("could not inspect {}", git_dir.display()))
        }
    }
}

fn is_home_directory(directory: &Path) -> bool {
    let Some(home) = std::env::var_os("HOME") else {
        return false;
    };
    match (
        std::fs::canonicalize(directory),
        std::fs::canonicalize(PathBuf::from(home)),
    ) {
        (Ok(directory), Ok(home)) => directory == home,
        _ => false,
    }
}

/// Remove group and other permissions from one path without following a
/// symlink.
fn restrict_to_owner(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect {}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    let mode = metadata.permissions().mode();
    if mode & 0o077 != 0 {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7700))
            .with_context(|| format!("could not make {} private", path.display()))?;
    }
    Ok(())
}

fn restrict_tree_to_owner(root: &Path) -> Result<()> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        restrict_to_owner(&path)?;
        let metadata = std::fs::symlink_metadata(&path)
            .with_context(|| format!("could not inspect {}", path.display()))?;
        if metadata.is_dir() {
            for entry in std::fs::read_dir(&path)
                .with_context(|| format!("could not read {}", path.display()))?
            {
                pending.push(
                    entry
                        .with_context(|| format!("could not read {}", path.display()))?
                        .path(),
                );
            }
        }
    }
    Ok(())
}

fn library_primary_name(config_path: &Path) -> Result<&str> {
    config_path
        .file_name()
        .and_then(|name| name.to_str())
        .context("configuration filename must be valid UTF-8")
}

fn commit_library(directory: &Path, primary: &str, message: &str) -> Result<bool> {
    let primary_pathspec = format!(":(literal){primary}");
    // `-A` is essential here: if the final snippets.d file is deleted, the
    // directory disappears and therefore cannot be selected by an existence
    // check. Git still understands the pathspec and stages the deletion.
    let mut add = vec!["add", "-A", "--"];
    for path in [".gitignore", "snippets.d"] {
        let present = directory.join(path).exists();
        let tracked = !present
            && git_ok(directory, &["ls-files", "--", path]).is_ok_and(|output| !output.is_empty());
        if present || tracked {
            add.push(path);
        }
    }
    if add.len() > 3 {
        git_ok(directory, &add)?;
    }
    let primary_present = directory.join(primary).exists();
    let primary_tracked = !primary_present
        && git_ok(directory, &["ls-files", "--", &primary_pathspec])
            .is_ok_and(|output| !output.is_empty());
    if primary_present || primary_tracked {
        // The default ignore rule excludes the entire config directory. Force
        // only this exact literal primary path, never the snippet directory.
        git_ok(directory, &["add", "-A", "-f", "--", &primary_pathspec])?;
    }
    // The index may already hold unrelated staged files. Commit only the
    // exact library paths that changed, so nothing else can be published.
    let mut library_paths = Vec::new();
    git_records(
        directory,
        &[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "-z",
            "--",
            ".gitignore",
            &primary_pathspec,
            "snippets.d",
        ],
        None,
        LIBRARY_LISTING,
        |path| {
            if is_library_path(path, primary) {
                library_paths.extend_from_slice(b":(literal)");
                library_paths.extend_from_slice(path.as_bytes());
                library_paths.push(0);
            }
            Ok(())
        },
    )?;
    if library_paths.is_empty() {
        return Ok(false);
    }
    // The paths go through stdin: a large library's paths would not fit
    // the argument list.
    let commit = [
        "commit",
        "--quiet",
        "--only",
        "-m",
        message,
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ];
    let output = run_git(
        directory,
        &commit,
        Some(library_paths),
        false,
        None,
        false,
        &[],
        &mut |_| Ok(()),
    )
    .and_then(|(status, stderr)| {
        if status.success() {
            Ok(())
        } else {
            bail!(
                "git commit failed: {}",
                redact_git_diagnostic(String::from_utf8_lossy(&stderr).trim())
            )
        }
    });
    output.context(
        "could not commit; set git user.name and user.email (globally or in the library repository)",
    )?;
    Ok(true)
}

/// Paths `wayexpand sync` is allowed to commit and publish.
fn is_library_path(path: &str, primary: &str) -> bool {
    path == ".gitignore"
        || path == primary
        || path
            .strip_prefix("snippets.d/")
            .is_some_and(|name| !name.contains('/') && name.ends_with(".toml") && name != ".toml")
}

/// Refuse a tree unless every entry is an allowlisted library path stored as
/// an ordinary file blob (not a symlink, submodule, or other special mode).
fn verify_library_tree(directory: &Path, revision: &str, primary: &str) -> Result<()> {
    let mut foreign = Vec::new();
    git_records(
        directory,
        &["ls-tree", "-r", "-z", "--full-tree", revision],
        None,
        LIBRARY_LISTING,
        |entry| {
            if entry.is_empty() {
                return Ok(());
            }
            // `<mode> <type> <object>\t<path>`
            let (header, path) = entry
                .split_once('\t')
                .context("git ls-tree reported an unexpected entry")?;
            let mode = header.split(' ').next().unwrap_or_default();
            if (!matches!(mode, "100644" | "100755") || !is_library_path(path, primary))
                && foreign.len() < MAX_REPORTED_FOREIGN_PATHS
            {
                foreign.push(path.to_owned());
            }
            Ok(())
        },
    )?;
    if foreign.is_empty() {
        return Ok(());
    }
    foreign.sort_unstable();
    bail!(
        "refusing to sync: Git tree {revision} contains entries that are not plain snippet \
         library files ({}); your local library is unchanged",
        foreign.join(", ")
    )
}

/// The full ID of the commit `revision` names now. Everything a sync checks
/// and publishes is named by ID: a branch, HEAD or FETCH_HEAD can move in
/// between.
fn commit_id(directory: &Path, revision: &str) -> Result<String> {
    let id = git_ok(
        directory,
        &["rev-parse", "--verify", &format!("{revision}^{{commit}}")],
    )?;
    if !matches!(id.len(), 40 | 64) || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("git did not report a commit for {revision}");
    }
    Ok(id)
}

/// The branch the library is on, as a full reference name.
fn current_branch(directory: &Path) -> Result<String> {
    let output = git(directory, &["symbolic-ref", "--quiet", "HEAD"])?;
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || !branch.starts_with("refs/heads/") {
        bail!(
            "the library is not on a Git branch; check one out with git in {}",
            directory.display()
        );
    }
    Ok(branch)
}

/// Whether `ancestor` is in the history of `commit`. Git exits with 1 for
/// "no" and with something else when it could not tell.
fn is_ancestor(directory: &Path, ancestor: &str, commit: &str) -> Result<bool> {
    let output = git(
        directory,
        &["merge-base", "--is-ancestor", ancestor, commit],
    )?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "git merge-base failed: {}",
            redact_git_diagnostic(String::from_utf8_lossy(&output.stderr).trim())
        ),
    }
}

/// Refuse to push history that touches anything outside the library, such as
/// files committed by hand or by an older release. `candidate` is the commit
/// to publish and `base` the remote tip; without one, the whole history would
/// be published and is checked.
fn verify_outgoing_paths(
    directory: &Path,
    base: Option<&str>,
    candidate: &str,
    primary: &str,
) -> Result<()> {
    let range = base.map_or_else(
        || candidate.to_owned(),
        |base| format!("{base}..{candidate}"),
    );
    // With `-z` and an empty format, every path is NUL-terminated. Paths may
    // legally contain newlines, so splitting on them as well would let
    // `expansions.toml\nanything` pass as two allowlisted paths.
    let mut foreign = std::collections::BTreeSet::new();
    git_records(
        directory,
        &[
            "log",
            "--format=",
            "--name-only",
            "--no-renames",
            "-m",
            "-z",
            &range,
        ],
        None,
        OUTGOING_HISTORY_LISTING,
        |path| {
            if !path.is_empty()
                && !is_library_path(path, primary)
                && foreign.len() < MAX_REPORTED_FOREIGN_PATHS
            {
                foreign.insert(path.to_owned());
            }
            Ok(())
        },
    )?;
    if foreign.is_empty() {
        return Ok(());
    }
    let foreign: Vec<String> = foreign.into_iter().collect();
    bail!(
        "refusing to push: outgoing commits change files outside the snippet library ({}); \
         remove them from the history in {}",
        foreign.join(", "),
        directory.display()
    )
}

/// Refuse outgoing history that Git cannot show in full: in a shallow clone
/// the commits below the boundary are missing, so nothing can be said about
/// what they contain.
fn refuse_shallow_history(directory: &Path, base: Option<&str>, candidate: &str) -> Result<()> {
    let path = git_ok(directory, &["rev-parse", "--git-path", "shallow"])?;
    let boundary = match std::fs::read_to_string(directory.join(path)) {
        Ok(boundary) => boundary,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("could not read the shallow-clone boundary"),
    };
    let boundary: std::collections::HashSet<&str> = boundary.lines().map(str::trim).collect();
    let range = base.map_or_else(
        || candidate.to_owned(),
        |base| format!("{base}..{candidate}"),
    );
    git_records(
        directory,
        &["log", "--format=tformat:%H", "-z", &range],
        None,
        OUTGOING_HISTORY_LISTING,
        |commit| {
            if boundary.contains(commit) {
                bail!(
                    "refusing to push: this is a shallow clone and part of the outgoing history \
                     is missing; run `git fetch --unshallow` in {}",
                    directory.display()
                );
            }
            Ok(())
        },
    )
}

/// Points a test can act at, as another program would.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncStep {
    /// The library is about to move; its branch was just checked.
    BeforeAdvance,
    /// Git holds the branch and HEAD; no file has changed yet.
    BranchHeld,
    /// The files are updated; the branch has not moved yet.
    FilesUpdated,
    BeforePush,
}

/// Commit local changes, rebase onto the remote, re-validate, and push.
#[cfg(test)]
pub(crate) fn sync(config_path: &Path) -> Result<SyncReport> {
    sync_with_layer_check(config_path, false, None, &|_, _| Ok(()), &|_| ())
}

/// Synchronize a library with an explicit executable-content approval policy.
pub(crate) fn sync_with_policy(
    config_path: &Path,
    allow_executable: bool,
    approved_revision: Option<&str>,
) -> Result<SyncReport> {
    sync_with_layer_check(
        config_path,
        allow_executable,
        approved_revision,
        &layered_library_loads,
        &|_| (),
    )
}

/// The daemon loads the default library together with the organization
/// snippets and installed packs, which sync neither tracks nor validates. A
/// trigger defined in two of them stops the daemon loading the library.
fn layered_library_loads(config_path: &Path, staged: Option<&Path>) -> Result<()> {
    let policy = crate::doctor::policy::load_policy()?;
    let primary = library_primary_name(config_path)?;
    let staged_primary = staged.map(|dir| dir.join(primary));
    let staged_snippets = staged.map(|dir| dir.join("snippets.d"));
    let candidate = match (&staged_primary, &staged_snippets) {
        (Some(primary), Some(snippets)) => {
            wayexpand_core::Candidate::staged_library(primary, snippets)
        }
        _ => wayexpand_core::Candidate::default(),
    };
    wayexpand_core::EffectiveLibrary::load_candidate(config_path, &policy, &candidate)
        .map(drop)
        .map_err(|error| anyhow::anyhow!(error.safe_summary()))
}

/// A detached Git worktree of the library under `.git/`, where a pull is
/// combined and validated before the live library sees it. Removed on drop.
struct SyncStaging {
    repository: PathBuf,
    path: PathBuf,
}

impl SyncStaging {
    fn create(repository: &Path, revision: &str) -> Result<Self> {
        let path = repository
            .join(".git")
            .join(format!("wayexpand-sync-staging-{}", std::process::id()));
        if path.exists() {
            let _ = git(
                repository,
                &["worktree", "remove", "--force", &path.to_string_lossy()],
            );
            let _ = std::fs::remove_dir_all(&path);
        }
        let _ = git(repository, &["worktree", "prune"]);
        git_ok(
            repository,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                &path.to_string_lossy(),
                revision,
            ],
        )?;
        Ok(Self {
            repository: repository.to_path_buf(),
            path,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SyncStaging {
    fn drop(&mut self) {
        let _ = git(
            &self.repository,
            &[
                "worktree",
                "remove",
                "--force",
                &self.path.to_string_lossy(),
            ],
        );
        let _ = std::fs::remove_dir_all(&self.path);
        let _ = git(&self.repository, &["worktree", "prune"]);
    }
}

fn sync_with_layer_check(
    config_path: &Path,
    allow_executable: bool,
    approved_revision: Option<&str>,
    layers_load: &dyn Fn(&Path, Option<&Path>) -> Result<()>,
    at: &dyn Fn(SyncStep),
) -> Result<SyncReport> {
    let directory = config_path
        .parent()
        .context("configuration path has no directory")?
        .to_path_buf();
    if !directory.join(".git").exists() {
        bail!("the library is not a Git repository yet; run `wayexpand sync init [--remote URL]`");
    }
    let _lock = SyncLock::acquire(&directory)?;
    validate_library(config_path)?;
    validate_library_executable_policy(config_path, allow_executable)?;
    secure_library_repository(&directory)?;
    let primary = library_primary_name(config_path)?;
    let committed = commit_library(&directory, primary, "Sync WayExpand library")?;
    let remote = remote(&directory)?;
    let mut report = SyncReport {
        directory: directory.clone(),
        committed,
        pulled: false,
        pushed: false,
        newer_local_commits: false,
        upstream_recorded: false,
        remote: remote.clone(),
    };
    if remote.is_none() {
        return Ok(report);
    }
    let target = SyncTarget::pin(&directory)?;
    report.remote = Some(target.shown.clone());
    let branch = current_branch(&directory)?;
    let before = commit_id(&directory, &branch)?;
    // An error the layered library already has without the remote changes
    // (an organization layer, an installed pack) is not theirs, and must not
    // block a pull that may fix it; a new or different error must.
    let existing_layer_error = layers_load(config_path, None)
        .err()
        .map(|error| format!("{error:#}"));
    let fetched = if target.tip(&directory, PINNED_FETCH, &branch)?.is_some() {
        // Fetch first and inspect the remote tree before anything from it is
        // checked out: a remote must not be able to place arbitrary files,
        // symlinks, or submodules in the configuration directory. A reference
        // of our own, under the sync lock: other Git commands write
        // FETCH_HEAD too.
        const FETCHED: &str = "refs/wayexpand/fetched";
        target.git_ok(
            &directory,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                PINNED_FETCH,
                &format!("+{branch}:{FETCHED}"),
            ],
        )?;
        let fetched = commit_id(&directory, FETCHED)?;
        verify_library_tree(&directory, &fetched, primary)?;
        Some(fetched)
    } else {
        None
    };
    // Only history the publishing address lacks is checked below, so it must
    // have what was fetched. Usually both are one repository, reached for
    // example over HTTPS and SSH.
    if target.split && target.tip(&directory, PINNED_PUSH, &branch)? != fetched {
        bail!(
            "origin is read from one address and published to another, and the library's branch \
             is not the same at both; nothing was pushed and your library is unchanged. Use one \
             repository for both, or wait until the second has caught up (see `git remote -v` in {})",
            directory.display()
        );
    }
    // Combine and validate the result in a private staging worktree, also
    // when there is nothing to combine: what is published is this commit,
    // not the files that were checked before it was made. The live library
    // changes only by moving to an already validated commit, which Git
    // refuses rather than overwrite an edit saved meanwhile; it is never
    // hard-reset.
    let staging = SyncStaging::create(&directory, &before)?;
    if let Some(fetched) = &fetched {
        let rebase = git(staging.path(), &["rebase", "--quiet", fetched])?;
        if !rebase.status.success() {
            let _ = git(staging.path(), &["rebase", "--abort"]);
            bail!(
                "the remote library conflicts with local changes; your local library is unchanged. \
                 Resolve it with git in {}",
                directory.display()
            );
        }
    }
    let candidate = commit_id(staging.path(), "HEAD")?;
    restrict_library_permissions(staging.path(), primary);
    let staged_config = staging.path().join(primary);
    if let Err(error) = validate_library(&staged_config)
        .and_then(|()| validate_library_executable_policy(&staged_config, allow_executable))
        .and_then(|()| {
            match (
                layers_load(config_path, Some(staging.path())),
                &existing_layer_error,
            ) {
                (Ok(()), _) => Ok(()),
                (Err(error), Some(existing)) if format!("{error:#}") == *existing => Ok(()),
                (Err(error), _) => Err(error),
            }
        })
    {
        if fetched.is_none() {
            bail!("the committed library was refused ({error:#}); nothing was pushed");
        }
        bail!("remote changes were refused ({error:#}); kept the local library");
    }
    if let Some(fetched) = &fetched {
        if allow_executable && has_executable_content(&staged_config)? {
            // Approval is tied to the exact fetched object, never merely to a
            // branch name that can move between review and synchronization.
            if let Err(error) = validate_approved_revision(approved_revision, fetched) {
                bail!("remote executable approval failed: {error:#}; kept the local library");
            }
        }
    }
    drop(staging);
    // Everything that can refuse the result comes before the live library
    // moves to it.
    verify_outgoing_paths(&directory, fetched.as_deref(), &candidate, primary)?;
    refuse_shallow_history(&directory, fetched.as_deref(), &candidate)?;
    // The path history check prevents unrelated commits from being published;
    // inspect the actual outgoing tip too, so symlinks and special Git modes
    // cannot hide behind an otherwise allowlisted filename.
    verify_library_tree(&directory, &candidate, primary)?;
    if let Some(fetched) = &fetched {
        if !is_ancestor(&directory, fetched, &candidate)? {
            bail!("the combined library does not build on the remote one; nothing was pushed");
        }
        advance_library(&directory, &branch, &before, &candidate, at)?;
        // Only commits this library did not already have were pulled.
        report.pulled = !is_ancestor(&directory, fetched, &before)?;
        restrict_library_permissions(&directory, primary);
    }
    at(SyncStep::BeforePush);
    // The checked commit itself, never the branch by name. The lease makes the
    // remote refuse it unless its branch is still exactly where the history
    // was checked from (or still absent). It cannot overwrite anything: the
    // commit was just confirmed to build on that one.
    let lease = format!(
        "--force-with-lease={branch}:{}",
        fetched.as_deref().unwrap_or_default()
    );
    target
        .git_ok(
            &directory,
            &[
                "push",
                "--quiet",
                "--no-follow-tags",
                &lease,
                PINNED_PUSH,
                &format!("{candidate}:{branch}"),
            ],
        )
        .with_context(|| {
            if report.pulled {
                "the remote changes are in your library, but your own were not published"
            } else {
                "your changes were not published"
            }
        })?;
    report.pushed = true;
    // Published: nothing after this may report the sync as failed.
    // `--set-upstream` needs a branch as the source.
    let name = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
    report.upstream_recorded =
        [("remote", "origin"), ("merge", &*branch)]
            .into_iter()
            .all(|(key, value)| {
                git_ok(
                    &directory,
                    &["config", &format!("branch.{name}.{key}"), value],
                )
                .is_ok()
            });
    report.newer_local_commits =
        commit_id(&directory, &branch).map_or(true, |tip| tip != candidate);
    Ok(report)
}

/// A move of one branch, held open by a `git update-ref` process.
///
/// Once prepared, Git has confirmed that the branch is where it should be and
/// holds the locks on it and, while it is checked out, on HEAD. A commit or
/// checkout by another program fails until the move ends. If this process dies
/// Git sees its input close, gives up the move and removes the locks.
struct BranchMove {
    supervisor: ChildSupervisor,
    stdin: Option<ChildStdin>,
    replies: std::sync::mpsc::Receiver<String>,
}

impl BranchMove {
    fn prepare(directory: &Path, branch: &str, from: &str, to: &str) -> Result<Self> {
        let mut command = git_command(
            directory,
            &["update-ref", "-m", "wayexpand sync", "--stdin"],
        );
        configure_library_git(&mut command, &[]);
        configure_process_group(&mut command);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("could not run git; is it installed?")?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let mut this = Self {
            supervisor: ChildSupervisor::new(child),
            stdin,
            replies: {
                let (send, replies) = std::sync::mpsc::channel();
                let stdout = stdout.context("git stdout was not captured")?;
                // Ends with git, which `drop` makes sure of.
                thread::spawn(move || {
                    for line in io::BufRead::lines(io::BufReader::new(stdout)) {
                        let Ok(line) = line else { return };
                        if send.send(line).is_err() {
                            return;
                        }
                    }
                });
                replies
            },
        };
        this.send(&format!("start\nupdate {branch} {to} {from}\nprepare\n"))?;
        this.expect("start: ok")?;
        this.expect("prepare: ok")?;
        Ok(this)
    }

    fn send(&mut self, text: &str) -> Result<()> {
        let stdin = self.stdin.as_mut().context("git input is closed")?;
        io::Write::write_all(stdin, text.as_bytes()).context("git stopped early")
    }

    fn expect(&self, reply: &str) -> Result<()> {
        match self.replies.recv_timeout(GIT_TIMEOUT) {
            Ok(line) if line == reply => Ok(()),
            _ => bail!("git could not move the library's branch"),
        }
    }

    fn commit(mut self) -> Result<()> {
        self.send("commit\n")?;
        self.expect("commit: ok")
    }
}

impl Drop for BranchMove {
    fn drop(&mut self) {
        // Closing the input ends git, which undoes an unfinished move. Killing
        // it at once would leave its lock files behind.
        self.stdin = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && matches!(self.supervisor.has_exited(), Ok(false)) {
            thread::sleep(Duration::from_millis(5));
        }
        self.supervisor.kill_group();
        let _ = self.supervisor.reap();
    }
}

/// Move the checked-out library from `before` to the validated `candidate`.
///
/// `git reset` and `git merge` act on whichever branch is checked out when
/// they get to it, which another program may have changed since the check.
/// Here Git holds the branch first, then the files change, then the branch
/// moves, so a concurrent commit, checkout or reset either happened before
/// (and this stops) or is refused by Git.
fn advance_library(
    directory: &Path,
    branch: &str,
    before: &str,
    candidate: &str,
    at: &dyn Fn(SyncStep),
) -> Result<()> {
    const CHANGED: &str = "the local library changed while syncing; nothing was pulled and your \
                           edits are unchanged. Run the sync again";
    if current_branch(directory)? != branch || commit_id(directory, branch)? != before {
        bail!(CHANGED);
    }
    if candidate == before {
        return Ok(());
    }
    at(SyncStep::BeforeAdvance);
    let Ok(branch_move) = BranchMove::prepare(directory, branch, before, candidate) else {
        bail!(CHANGED);
    };
    // The branch may be held while another one is checked out.
    if current_branch(directory).ok().as_deref() != Some(branch) {
        bail!(CHANGED);
    }
    at(SyncStep::BranchHeld);
    // Updates only the files that differ, and nothing at all if one of them
    // has an uncommitted edit. It compares file times, so refresh those first:
    // changing permissions moves them.
    let move_files = |from: &str, to: &str| -> Result<bool> {
        let _ = git(directory, &["update-index", "-q", "--refresh"])?;
        Ok(git(directory, &["read-tree", "-m", "-u", from, to])?
            .status
            .success())
    };
    if !move_files(before, candidate)? {
        bail!(CHANGED);
    }
    at(SyncStep::FilesUpdated);
    if branch_move.commit().is_err() {
        // Not expected, as Git held the branch. Nothing is overwritten: an
        // edit made meanwhile makes this refuse as well.
        if commit_id(directory, branch)? != candidate {
            if move_files(candidate, before)? {
                bail!(CHANGED);
            }
            bail!(
                "the library's files were updated but its branch could not be moved; check \
                 `git status` in {}",
                directory.display()
            );
        }
    }
    Ok(())
}

fn has_executable_content(config_path: &Path) -> Result<bool> {
    let primary = Config::load_read_only(config_path)
        .map_err(|error| {
            anyhow::anyhow!("could not inspect synced library: {}", error.safe_summary())
        })?
        .config;
    if primary
        .expansion
        .iter()
        .any(|expansion| expansion.command.is_some())
        || !primary.hotkey.is_empty()
    {
        return Ok(true);
    }
    let directory = config_path
        .parent()
        .context("configuration path has no directory")?;
    for file in Config::layer_files(directory).map_err(|error| {
        anyhow::anyhow!("could not inspect synced layers: {}", error.safe_summary())
    })? {
        let layer = Config::load_read_only(&file)
            .map_err(|error| {
                anyhow::anyhow!("could not inspect synced layer: {}", error.safe_summary())
            })?
            .config;
        if layer
            .expansion
            .iter()
            .any(|expansion| expansion.command.is_some())
            || !layer.hotkey.is_empty()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Git writes files with the local umask; the library must not be group- or
/// world-writable to load, so pulled files are made private.
fn restrict_library_permissions(directory: &Path, primary: &str) {
    use std::os::unix::fs::PermissionsExt;
    // Never follow a symlink: chmod through one changes its target, which
    // can be any file the user owns.
    let private = |path: &Path| {
        if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    };
    private(&directory.join(primary));
    let snippets = directory.join("snippets.d");
    if std::fs::symlink_metadata(&snippets).is_ok_and(|metadata| metadata.file_type().is_dir()) {
        let _ = std::fs::set_permissions(&snippets, std::fs::Permissions::from_mode(0o700));
    }
    if let Ok(entries) = std::fs::read_dir(snippets) {
        for entry in entries.flatten() {
            if entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "toml")
            {
                private(&entry.path());
            }
        }
    }
}

/// A short human summary of the repository state.
pub(crate) fn status(config_path: &Path) -> Result<String> {
    let directory = config_path
        .parent()
        .context("configuration path has no directory")?;
    if !directory.join(".git").exists() {
        return Ok("not synchronized (run `wayexpand sync init [--remote URL]`)".into());
    }
    let remote = remote(directory)?.unwrap_or_else(|| "none".into());
    let mut changed = false;
    git_records(
        directory,
        &["status", "--porcelain", "-z"],
        None,
        OUTGOING_HISTORY_LISTING,
        |entry| {
            changed |= !entry.is_empty();
            Ok(())
        },
    )?;
    let last = git_ok(directory, &["log", "-1", "--format=%cr: %s"]).unwrap_or_default();
    Ok(format!(
        "repository: {}\nremote: {remote}\nlocal changes: {}\nlast commit: {last}",
        directory.display(),
        if changed { "yes" } else { "none" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_DIRECTORY_SEQUENCE: AtomicU64 = AtomicU64::new(1);

    fn test_directory() -> PathBuf {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock is after the Unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "wayexpand-sync-test-{}-{suffix}-{}",
            std::process::id(),
            TEST_DIRECTORY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn prepare_repository() -> (PathBuf, PathBuf) {
        let directory = test_directory();
        std::fs::create_dir_all(&directory).expect("create test repository directory");
        std::fs::set_permissions(
            &directory,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .expect("restrict test repository directory");
        let config_path = directory.join("expansions.toml");
        std::fs::write(
            &config_path,
            "[[expansion]]\ntrigger = \";test\"\nreplacement = \"ok\"\n",
        )
        .expect("write test configuration");
        std::fs::set_permissions(
            &config_path,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .expect("restrict test configuration");
        git_ok(&directory, &["init", "--quiet"]).expect("initialize test repository");
        git_ok(&directory, &["config", "user.name", "WayExpand Test"])
            .expect("configure test Git user name");
        git_ok(
            &directory,
            &["config", "user.email", "wayexpand-test@example.invalid"],
        )
        .expect("configure test Git user email");
        (directory, config_path)
    }

    #[test]
    fn sync_keeps_the_library_and_its_history_private_under_a_permissive_umask() {
        use std::os::unix::fs::PermissionsExt;
        fn assert_private_tree(root: &Path) {
            let mut pending = vec![root.to_path_buf()];
            while let Some(path) = pending.pop() {
                let metadata = std::fs::symlink_metadata(&path).unwrap();
                assert_eq!(
                    metadata.permissions().mode() & 0o077,
                    0,
                    "{} is accessible to other users",
                    path.display()
                );
                if metadata.is_dir() {
                    pending.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
                }
            }
        }
        // SAFETY: umask only affects the mode of files created afterwards.
        let previous_umask = unsafe { libc::umask(0o022) };
        let (directory, config_path) = prepare_repository();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A repository committed before this hardening has world-readable
        // objects; the first sync must repair it.
        git_ok(&directory, &["add", "-f", "expansions.toml"]).unwrap();
        git_ok(&directory, &["commit", "--quiet", "-m", "pre-existing"]).unwrap();
        let readable_object = |root: &Path| {
            let mut pending = vec![root.join(".git/objects")];
            while let Some(path) = pending.pop() {
                let metadata = std::fs::symlink_metadata(&path).unwrap();
                if metadata.is_dir() {
                    pending.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
                } else if metadata.permissions().mode() & 0o044 != 0 {
                    return true;
                }
            }
            false
        };
        assert!(
            readable_object(&directory),
            "the fixture must start with world-readable Git objects"
        );

        std::fs::write(
            &config_path,
            "[[expansion]]\ntrigger = \";test\"\nreplacement = \"changed\"\n",
        )
        .unwrap();
        init(&config_path, None).expect("sync init");
        unsafe { libc::umask(previous_umask) };

        let directory_mode = std::fs::metadata(&directory).unwrap().permissions().mode();
        assert_eq!(directory_mode & 0o777, 0o700);
        assert_eq!(
            git_ok(&directory, &["config", "core.sharedRepository"])
                .unwrap()
                .trim(),
            "0600"
        );
        // Objects written both before and by the new commit are private.
        assert_private_tree(&directory.join(".git/objects"));
        assert_eq!(
            std::fs::metadata(directory.join(".git"))
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn synced_libraries_reject_commands_and_hotkeys_by_default() {
        let directory = test_directory();
        std::fs::create_dir_all(&directory).expect("create policy test directory");
        std::fs::set_permissions(
            &directory,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .expect("restrict policy test directory");
        let config_path = directory.join("expansions.toml");
        std::fs::write(
            &config_path,
            "[[expansion]]\ntrigger = \";run\"\nreplacement = \"\"\n[expansion.command]\nprogram = \"/bin/true\"\n",
        )
        .expect("write command-backed configuration");
        std::fs::set_permissions(
            &config_path,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .expect("restrict command-backed configuration");
        let error = validate_library_executable_policy(&config_path, false)
            .expect_err("commands must require explicit approval");
        assert!(error.to_string().contains("executable content is disabled"));
        assert!(
            !error.to_string().contains(";run"),
            "the rejected trigger must not be included in the error"
        );

        std::fs::write(
            &config_path,
            "[[hotkey]]\nchord = \"Ctrl+Alt+W\"\n[hotkey.command]\nprogram = \"/bin/true\"\n",
        )
        .expect("write hotkey configuration");
        let error = validate_library_executable_policy(&config_path, false)
            .expect_err("hotkeys must require explicit approval");
        assert!(error.to_string().contains("executable hotkey"));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn executable_approval_requires_the_exact_full_revision() {
        let fetched = "0123456789abcdef0123456789abcdef01234567";
        assert!(validate_approved_revision(Some(fetched), fetched).is_ok());
        assert!(validate_approved_revision(Some(&fetched[..39]), fetched).is_err());
        assert!(validate_approved_revision(Some(&"f".repeat(40)), fetched).is_err());
        assert!(validate_approved_revision(None, fetched).is_err());
    }

    #[test]
    fn outgoing_history_rejects_paths_with_embedded_newlines() {
        let (directory, _config_path) = prepare_repository();
        git_ok(&directory, &["add", "expansions.toml"]).unwrap();
        git_ok(&directory, &["commit", "--quiet", "-m", "library"]).unwrap();
        let hidden = directory.join("expansions.toml\nsnippets.d");
        std::fs::create_dir(&hidden).unwrap();
        std::fs::write(hidden.join("private.toml"), "secret\n").unwrap();
        git_ok(&directory, &["add", "--all"]).unwrap();
        git_ok(&directory, &["commit", "--quiet", "-m", "smuggle"]).unwrap();
        std::fs::remove_dir_all(&hidden).unwrap();
        git_ok(&directory, &["add", "--all"]).unwrap();
        git_ok(&directory, &["commit", "--quiet", "-m", "hide"]).unwrap();

        // The file is gone from HEAD, so only the history check can catch it.
        verify_library_tree(&directory, "HEAD", "expansions.toml").unwrap();
        let error = verify_outgoing_paths(&directory, None, "HEAD", "expansions.toml").unwrap_err();
        assert!(
            error.to_string().contains("outside the snippet library"),
            "{error:#}"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn git_output_is_bounded() {
        assert_eq!(read_git_output(&b"git output"[..]).unwrap(), b"git output");
        assert!(read_git_output(&vec![b'x'; MAX_GIT_OUTPUT_BYTES + 1][..]).is_err());
    }

    #[test]
    fn git_output_drain_yields_for_continuous_output() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "yes wayexpand"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn continuous-output child");
        let mut stdout = child.stdout.take().expect("child stdout");
        set_nonblocking(&stdout).expect("make stdout nonblocking");
        let mut output = Vec::new();
        let started = Instant::now();
        let _ = drain_git_output(&mut stdout, &mut |chunk| {
            output.extend_from_slice(chunk);
            Ok(())
        })
        .expect("drain output");
        assert!(started.elapsed() < Duration::from_secs(1));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn git_stdin_writer_yields_when_a_child_stops_reading() {
        let mut command = Command::new("/bin/sleep");
        command
            .arg("10")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_process_group(&mut command);
        let mut child = command
            .spawn()
            .expect("start a child that does not read stdin");
        let mut pipe = Some(child.stdin.take().expect("capture stdin"));
        let mut supervisor = ChildSupervisor::new(child);
        set_nonblocking(pipe.as_ref().unwrap()).expect("make test pipe nonblocking");
        let input = vec![b'x'; 1024 * 1024];
        let mut offset = 0;
        let started = Instant::now();

        write_git_input(&mut pipe, &input, &mut offset).expect("nonblocking write yields");

        assert!(
            offset < input.len(),
            "the unconsumed input should fill the pipe"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        drop(pipe);
        supervisor.kill_group();
        let _ = supervisor.reap();
    }

    #[test]
    fn sync_uses_a_generic_commit_message() {
        let (directory, config_path) = prepare_repository();
        sync(&config_path).expect("sync local library");
        let message =
            git_ok(&directory, &["log", "-1", "--format=%s"]).expect("read commit message");
        assert_eq!(message, "Sync WayExpand library");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn validation_includes_snippet_layers() {
        let (directory, config_path) = prepare_repository();
        let snippets = directory.join("snippets.d");
        std::fs::create_dir(&snippets).expect("create snippets directory");
        std::fs::set_permissions(
            &snippets,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .expect("restrict snippets directory");
        let invalid = snippets.join("broken.toml");
        std::fs::write(&invalid, "this is not valid toml = [").expect("write invalid snippet");
        std::fs::set_permissions(
            &invalid,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .expect("restrict invalid snippet");
        assert!(validate_library(&config_path).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn validation_rejects_duplicate_base_and_layer_entries() {
        let (directory, config_path) = prepare_repository();
        std::fs::write(
            &config_path,
            "[[expansion]]\ntrigger = \";duplicate\"\nreplacement = \"base\"\n",
        )
        .expect("write base snippet");
        std::fs::set_permissions(
            &config_path,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .expect("restrict base snippet");
        let snippets = directory.join("snippets.d");
        std::fs::create_dir(&snippets).expect("create snippets directory");
        std::fs::set_permissions(
            &snippets,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .expect("restrict snippets directory");
        let duplicate = snippets.join("duplicate.toml");
        std::fs::write(
            &duplicate,
            "[[expansion]]\ntrigger = \";duplicate\"\nreplacement = \"layer\"\n",
        )
        .expect("write duplicate layer");
        std::fs::set_permissions(
            &duplicate,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .expect("restrict duplicate layer");

        assert!(validate_library(&config_path).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn sync_validation_refuses_symlinked_layers() {
        use std::os::unix::fs::PermissionsExt;
        let (directory, config_path) = prepare_repository();
        let snippets = directory.join("snippets.d");
        std::fs::create_dir(&snippets).expect("create snippets directory");
        std::fs::set_permissions(&snippets, std::fs::Permissions::from_mode(0o700))
            .expect("restrict snippets directory");
        let target = directory.join("outside.toml");
        std::fs::write(
            &target,
            "[[expansion]]\ntrigger = \";t\"\nreplacement = \"x\"\n",
        )
        .expect("write target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))
            .expect("restrict target");
        std::os::unix::fs::symlink(&target, snippets.join("linked.toml")).expect("symlink layer");

        // The loader accepts the link; sync refuses to track it.
        Config::validate_layer_files(&config_path).expect("loader follows layer symlinks");
        let error = validate_library(&config_path).expect_err("sync tracks plain files only");
        assert!(format!("{error:#}").contains("linked.toml"), "{error:#}");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn deleting_last_snippet_is_staged_as_a_git_deletion() {
        let (directory, _config_path) = prepare_repository();
        let snippets = directory.join("snippets.d");
        std::fs::create_dir(&snippets).expect("create snippets directory");
        std::fs::set_permissions(
            &snippets,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .expect("restrict snippets directory");
        let snippet = snippets.join("old.toml");
        std::fs::write(
            &snippet,
            "[[expansion]]\ntrigger = \";old\"\nreplacement = \"x\"\n",
        )
        .expect("write snippet");
        std::fs::set_permissions(
            &snippet,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .expect("restrict snippet");
        commit_library(&directory, "expansions.toml", "add snippet").expect("commit snippet");
        std::fs::remove_file(snippet).expect("delete snippet");
        std::fs::remove_dir(snippets).expect("delete empty snippets directory");
        assert!(
            commit_library(&directory, "expansions.toml", "remove snippet")
                .expect("commit deletion")
        );
        let tracked = git_ok(&directory, &["ls-tree", "-r", "--name-only", "HEAD"])
            .expect("list tracked files");
        assert!(!tracked.lines().any(|path| path == "snippets.d/old.toml"));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn library_commit_excludes_unrelated_staged_files() {
        let (directory, config_path) = prepare_repository();
        // Bypass the managed .gitignore the way a user's own tooling might.
        std::fs::write(directory.join("private.txt"), "secret").expect("write private file");
        git_ok(&directory, &["add", "--force", "private.txt"]).expect("stage private file");

        init(&config_path, None).expect("initialize library");

        let committed = git_ok(&directory, &["show", "--name-only", "--format=", "HEAD"])
            .expect("list committed files");
        assert!(committed.lines().any(|path| path == "expansions.toml"));
        assert!(!committed.lines().any(|path| path == "private.txt"));
        let still_staged =
            git_ok(&directory, &["diff", "--cached", "--name-only"]).expect("list staged files");
        assert_eq!(still_staged, "private.txt");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn sync_refuses_to_push_history_outside_the_library() {
        let (directory, config_path) = prepare_repository();
        let remote_directory = test_directory();
        std::fs::create_dir_all(&remote_directory).expect("create remote directory");
        git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
        let remote_url = remote_directory.display().to_string();
        init(&config_path, Some(&remote_url)).expect("initialize library");
        assert!(
            sync(&config_path)
                .expect("library-only history syncs")
                .pushed
        );
        let published = git_ok(&remote_directory, &["rev-parse", "HEAD"]).expect("remote tip");
        std::fs::write(directory.join("private.txt"), "secret").expect("write private file");
        git_ok(&directory, &["add", "--force", "private.txt"]).expect("stage private file");
        git_ok(&directory, &["commit", "--quiet", "-m", "manual"]).expect("manual commit");

        let error = sync(&config_path).expect_err("foreign history must not be pushed");
        assert!(format!("{error:#}").contains("private.txt"));
        assert_eq!(
            git_ok(&remote_directory, &["rev-parse", "HEAD"]).expect("remote tip"),
            published,
            "the foreign commit must not reach the remote"
        );
        let _ = std::fs::remove_dir_all(directory);
        let _ = std::fs::remove_dir_all(remote_directory);
    }

    /// Publish `files` (path, contents, symlink target) from a second clone so
    /// they arrive at `directory` through the remote.
    fn push_from_another_clone(remote_url: &str, files: &[(&str, &str, bool)]) {
        let clone = test_directory();
        let output = Command::new("git")
            .args(["clone", "--quiet", remote_url])
            .arg(&clone)
            .output()
            .expect("clone remote");
        assert!(output.status.success());
        git_ok(&clone, &["config", "user.name", "Remote"]).expect("configure clone");
        git_ok(&clone, &["config", "user.email", "remote@example.invalid"])
            .expect("configure clone");
        for (path, contents, symlink) in files {
            let target = clone.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).expect("create parent");
            if *symlink {
                std::os::unix::fs::symlink(contents, &target).expect("create symlink");
            } else {
                std::fs::write(&target, contents).expect("write file");
            }
            git_ok(&clone, &["add", "--force", path]).expect("stage remote file");
        }
        git_ok(&clone, &["commit", "--quiet", "-m", "remote change"]).expect("commit");
        git_ok(&clone, &["push", "--quiet"]).expect("push remote change");
        let _ = std::fs::remove_dir_all(clone);
    }

    #[test]
    fn a_library_too_large_for_one_output_block_still_syncs() {
        let (directory, config_path) = prepare_repository();
        let remote_directory = test_directory();
        std::fs::create_dir_all(&remote_directory).expect("create remote directory");
        git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
        let remote_url = remote_directory.display().to_string();
        init(&config_path, Some(&remote_url)).expect("initialize library");
        // 2,000 layers with long names: the tree listing alone is several
        // times MAX_GIT_OUTPUT_BYTES, and the paths overflow nothing.
        let layers = 2_000;
        let snippets = directory.join("snippets.d");
        std::fs::create_dir_all(&snippets).expect("create snippets.d");
        std::fs::set_permissions(&snippets, PermissionsExt::from_mode(0o700))
            .expect("restrict snippets.d");
        for index in 0..layers {
            let layer = snippets.join(format!("{}-{index:04}.toml", "layer".repeat(30)));
            std::fs::write(
                &layer,
                format!("[[expansion]]\ntrigger = \";layer{index}\"\nreplacement = \"ok\"\n"),
            )
            .expect("write layer");
            std::fs::set_permissions(&layer, PermissionsExt::from_mode(0o600))
                .expect("restrict layer");
        }
        let report = sync(&config_path).expect("sync a large library");
        assert!(report.committed && report.pushed);
        let mut published = 0;
        git_records(
            &remote_directory,
            &["ls-tree", "-r", "-z", "--name-only", "HEAD"],
            None,
            LIBRARY_LISTING,
            |path| {
                published += usize::from(path.starts_with("snippets.d/"));
                Ok(())
            },
        )
        .expect("list the published tree");
        assert_eq!(published, layers);
        assert!(status(&config_path)
            .expect("status of a large library")
            .contains("local changes: none"));
        let _ = std::fs::remove_dir_all(directory);
        let _ = std::fs::remove_dir_all(remote_directory);
    }

    #[test]
    fn git_listings_beyond_their_limits_fail_closed() {
        let (directory, config_path) = prepare_repository();
        sync(&config_path).expect("sync local library");
        let listing = |limits| {
            git_records(
                &directory,
                &["ls-tree", "-r", "-z", "--full-tree", "HEAD"],
                None,
                limits,
                |_| Ok(()),
            )
        };
        let entries = RecordLimits {
            records: 0,
            record_bytes: MAX_GIT_RECORD_BYTES,
        };
        assert!(format!("{:#}", listing(entries).unwrap_err()).contains("more than 0 entries"));
        let long = RecordLimits {
            records: MAX_LIBRARY_FILES,
            record_bytes: 8,
        };
        assert!(format!("{:#}", listing(long).unwrap_err()).contains("longer than 8 bytes"));
        assert!(listing(LIBRARY_LISTING).is_ok());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn sync_refuses_remote_symlinks_and_foreign_files_before_checkout() {
        for (path, contents, symlink) in [
            ("snippets.d/evil.toml", "/etc/passwd", true),
            ("autostart.sh", "#!/bin/sh\n", false),
        ] {
            let (directory, config_path) = prepare_repository();
            let remote_directory = test_directory();
            std::fs::create_dir_all(&remote_directory).expect("create remote directory");
            git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
            let remote_url = remote_directory.display().to_string();
            init(&config_path, Some(&remote_url)).expect("initialize library");
            assert!(sync(&config_path).expect("initial sync").pushed);
            push_from_another_clone(&remote_url, &[(path, contents, symlink)]);

            let error = sync(&config_path).expect_err("unsafe remote content is refused");
            assert!(format!("{error:#}").contains(path), "{error:#}");
            assert!(
                std::fs::symlink_metadata(directory.join(path)).is_err(),
                "{path} must not be checked out"
            );
            let _ = std::fs::remove_dir_all(directory);
            let _ = std::fs::remove_dir_all(remote_directory);
        }
    }

    #[test]
    fn sync_rebases_onto_a_remote_library_change() {
        let (directory, config_path) = prepare_repository();
        let remote_directory = test_directory();
        std::fs::create_dir_all(&remote_directory).expect("create remote directory");
        git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
        let remote_url = remote_directory.display().to_string();
        init(&config_path, Some(&remote_url)).expect("initialize library");
        assert!(sync(&config_path).expect("initial sync").pushed);
        push_from_another_clone(
            &remote_url,
            &[(
                "snippets.d/team.toml",
                "[[expansion]]\ntrigger = \";team\"\nreplacement = \"ok\"\n",
                false,
            )],
        );

        let report = sync(&config_path).expect("library-only remote change syncs");

        assert!(report.pulled && report.pushed);
        assert!(directory.join("snippets.d/team.toml").is_file());
        // Nothing new on the remote: nothing was pulled.
        let report = sync(&config_path).expect("an up-to-date library syncs");
        assert!(!report.committed && !report.pulled, "{report:?}");
        let _ = std::fs::remove_dir_all(directory);
        let _ = std::fs::remove_dir_all(remote_directory);
    }

    /// Sync validates only the files it tracks. A remote change that makes
    /// the default library fail to load with its other layers (an installed
    /// pack, organization snippets) is undone like any invalid change.
    #[test]
    fn remote_changes_that_break_other_layers_are_not_kept() {
        let (directory, config_path) = prepare_repository();
        let remote_directory = test_directory();
        std::fs::create_dir_all(&remote_directory).expect("create remote directory");
        git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
        let remote_url = remote_directory.display().to_string();
        init(&config_path, Some(&remote_url)).expect("initialize library");
        assert!(sync(&config_path).expect("initial sync").pushed);
        push_from_another_clone(
            &remote_url,
            &[(
                "snippets.d/team.toml",
                "[[expansion]]\ntrigger = \";team\"\nreplacement = \"ok\"\n",
                false,
            )],
        );
        // Stands in for an installed pack that already defines `;team`.
        let team = directory.join("snippets.d/team.toml");
        let candidate_checked = std::cell::Cell::new(false);
        let pack_has_team = |_: &Path, staged: Option<&Path>| {
            let root = staged.unwrap_or(&directory);
            candidate_checked.set(candidate_checked.get() || staged.is_some());
            if root.join("snippets.d/team.toml").exists() {
                bail!("library fail to load with its other layers: duplicate trigger")
            }
            Ok(())
        };

        let error = sync_with_layer_check(&config_path, false, None, &pack_has_team, &|_| ())
            .expect_err("a clash with another layer is refused");

        assert!(format!("{error:#}").contains("kept the local library"));
        assert!(
            candidate_checked.get(),
            "the staged result was never checked"
        );
        assert!(!team.exists());
        assert_no_staging_left(&directory);
        let _ = std::fs::remove_dir_all(directory);
        let _ = std::fs::remove_dir_all(remote_directory);
    }

    fn assert_no_staging_left(directory: &Path) {
        let leftovers: Vec<_> = std::fs::read_dir(directory.join(".git"))
            .expect("read .git")
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with("wayexpand-sync-staging"))
            .collect();
        assert!(leftovers.is_empty(), "staging left behind: {leftovers:?}");
        let worktrees = git_ok(directory, &["worktree", "list", "--porcelain"]).unwrap();
        assert_eq!(worktrees.matches("worktree ").count(), 1, "{worktrees}");
    }

    /// WX-1228-04: a rejected pull never rewrites the live library. An
    /// edit saved while the sync validates (uncommitted, so a hard reset
    /// would have destroyed it) survives, byte for byte.
    #[test]
    fn a_rejected_pull_keeps_an_edit_saved_during_the_sync() {
        let (directory, config_path) = prepare_repository();
        let remote_directory = test_directory();
        std::fs::create_dir_all(&remote_directory).expect("create remote directory");
        git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
        let remote_url = remote_directory.display().to_string();
        init(&config_path, Some(&remote_url)).expect("initialize library");
        assert!(sync(&config_path).expect("initial sync").pushed);
        push_from_another_clone(
            &remote_url,
            &[(
                "snippets.d/team.toml",
                "[[expansion]]\ntrigger = \";team\"\nreplacement = \"ok\"\n",
                false,
            )],
        );
        let edited = "[[expansion]]\ntrigger = \";mine\"\nreplacement = \"saved during sync\"\n";
        let reject_and_edit = |_: &Path, staged: Option<&Path>| {
            if staged.is_some() {
                // The editor saves while the staged result is checked.
                std::fs::write(&config_path, edited).unwrap();
                bail!("library fail to load with its other layers: duplicate trigger")
            }
            Ok(())
        };

        let error = sync_with_layer_check(&config_path, false, None, &reject_and_edit, &|_| ())
            .expect_err("the pull is refused");

        assert!(
            format!("{error:#}").contains("kept the local library"),
            "{error:#}"
        );
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), edited);
        assert!(!directory.join("snippets.d/team.toml").exists());
        assert_no_staging_left(&directory);
        let _ = std::fs::remove_dir_all(directory);
        let _ = std::fs::remove_dir_all(remote_directory);
    }

    /// An accepted pull meets an edit saved meanwhile to a file it changes:
    /// Git refuses the fast-forward, so the edit survives and nothing is
    /// pulled; the next sync commits the edit and combines both.
    #[test]
    fn an_accepted_pull_does_not_overwrite_an_edit_saved_during_the_sync() {
        let (directory, config_path) = prepare_repository();
        let remote_directory = test_directory();
        std::fs::create_dir_all(&remote_directory).expect("create remote directory");
        git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
        let remote_url = remote_directory.display().to_string();
        init(&config_path, Some(&remote_url)).expect("initialize library");
        assert!(sync(&config_path).expect("initial sync").pushed);
        push_from_another_clone(
            &remote_url,
            &[(
                "snippets.d/team.toml",
                "[[expansion]]\ntrigger = \";team\"\nreplacement = \"remote\"\n",
                false,
            )],
        );
        let team = directory.join("snippets.d/team.toml");
        let local = "[[expansion]]\ntrigger = \";team2\"\nreplacement = \"local\"\n";
        let edit_meanwhile = |_: &Path, staged: Option<&Path>| {
            if staged.is_some() {
                std::fs::create_dir_all(team.parent().unwrap()).unwrap();
                std::fs::write(&team, local).unwrap();
            }
            Ok(())
        };

        let error = sync_with_layer_check(&config_path, false, None, &edit_meanwhile, &|_| ())
            .expect_err("the fast-forward is refused");

        assert!(
            format!("{error:#}").contains("changed while syncing"),
            "{error:#}"
        );
        assert_eq!(std::fs::read_to_string(&team).unwrap(), local);
        assert_no_staging_left(&directory);
        let _ = std::fs::remove_dir_all(directory);
        let _ = std::fs::remove_dir_all(remote_directory);
    }

    /// The user's own Git settings must not change what the safety checks
    /// read. `log.showSignature` mixes signature text into the listing of
    /// outgoing files, which then refused every push of signed commits;
    /// `log.showRoot=false` leaves out the first commit's files, so a first
    /// push could publish a file outside the library.
    #[test]
    fn git_log_settings_do_not_change_what_is_checked_before_a_push() {
        let (directory, _) = prepare_repository();
        let key = directory.join(".git").join("signing-key");
        let generated = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status();
        let signing = generated.is_ok_and(|status| status.success());
        std::fs::write(directory.join("private.txt"), "not a snippet").unwrap();
        git_ok(&directory, &["add", "-f", "private.txt"]).unwrap();
        git_ok(&directory, &["commit", "--quiet", "-m", "private"]).unwrap();
        git_ok(&directory, &["rm", "--quiet", "private.txt"]).unwrap();
        git_ok(&directory, &["add", "-f", "expansions.toml"]).unwrap();
        if signing {
            for (name, value) in [
                ("gpg.format", "ssh"),
                ("user.signingKey", key.to_str().unwrap()),
                ("commit.gpgSign", "true"),
                ("log.showSignature", "true"),
            ] {
                git_ok(&directory, &["config", name, value]).unwrap();
            }
        }
        git_ok(&directory, &["commit", "--quiet", "-m", "library"]).unwrap();
        git_ok(&directory, &["config", "log.showRoot", "false"]).unwrap();

        // The signed commit touches `private.txt` too, so leave it out of
        // this range by checking a further, library-only commit.
        let base = git_ok(&directory, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(
            directory.join("expansions.toml"),
            "[[expansion]]\ntrigger = \";test\"\nreplacement = \"two\"\n",
        )
        .unwrap();
        git_ok(&directory, &["commit", "--quiet", "-am", "more"]).unwrap();
        verify_outgoing_paths(&directory, Some(&base), "HEAD", "expansions.toml").unwrap();

        // Only the first commit's tree: its file must be seen.
        let root = git_ok(&directory, &["rev-list", "--max-parents=0", "HEAD"]).unwrap();
        git_ok(&directory, &["checkout", "--quiet", &root]).unwrap();
        let error = verify_outgoing_paths(&directory, None, "HEAD", "expansions.toml").unwrap_err();
        assert!(error.to_string().contains("private.txt"), "{error}");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn sync_runs_no_git_hooks() {
        use std::os::unix::fs::PermissionsExt;

        let (directory, config_path) = prepare_repository();
        let remote_directory = test_directory();
        std::fs::create_dir_all(&remote_directory).expect("create remote directory");
        git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
        let remote_url = remote_directory.display().to_string();
        init(&config_path, Some(&remote_url)).expect("initialize library");
        assert!(sync(&config_path).expect("initial sync").pushed);

        let marker = remote_directory.with_extension("hook-ran");
        let hooks = directory.join(".git/hooks");
        std::fs::create_dir_all(&hooks).expect("create hooks directory");
        for hook in [
            "pre-commit",
            "commit-msg",
            "post-commit",
            "post-checkout",
            "post-rewrite",
            "pre-rebase",
            "pre-push",
            "reference-transaction",
        ] {
            let path = hooks.join(hook);
            std::fs::write(
                &path,
                format!("#!/bin/sh\necho {hook} >> '{}'\n", marker.display()),
            )
            .expect("write hook");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("make hook executable");
        }
        push_from_another_clone(
            &remote_url,
            &[(
                "snippets.d/team.toml",
                "[[expansion]]\ntrigger = \";team\"\nreplacement = \"ok\"\n",
                false,
            )],
        );
        let mut library = std::fs::read_to_string(&config_path).expect("read library");
        library.push_str("\n[[expansion]]\ntrigger = \";mine\"\nreplacement = \"local\"\n");
        std::fs::write(&config_path, library).expect("change library");

        let report = sync(&config_path).expect("sync with hooks present");

        assert!(report.committed && report.pulled && report.pushed);
        assert!(
            !marker.exists(),
            "sync ran git hooks: {}",
            std::fs::read_to_string(&marker).unwrap_or_default()
        );
        let _ = std::fs::remove_dir_all(directory);
        let _ = std::fs::remove_dir_all(remote_directory);
    }

    #[test]
    fn custom_primary_permissions_are_repaired_after_remote_rebase() {
        use std::os::unix::fs::PermissionsExt;

        let (directory, default_path) = prepare_repository();
        let primary = "team library.toml";
        let config_path = directory.join(primary);
        std::fs::rename(default_path, &config_path).expect("rename primary configuration");
        let remote_directory = test_directory();
        std::fs::create_dir_all(&remote_directory).expect("create remote directory");
        git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
        let remote_url = remote_directory.display().to_string();
        init(&config_path, Some(&remote_url)).expect("initialize custom primary library");
        assert!(sync(&config_path).expect("initial sync").pushed);
        push_from_another_clone(
            &remote_url,
            &[(
                primary,
                "[[expansion]]\ntrigger = \":remote\"\nreplacement = \"updated\"\n",
                false,
            )],
        );

        let report = sync(&config_path).expect("custom-primary remote update is valid");

        assert!(report.pulled && report.pushed);
        assert_eq!(
            std::fs::metadata(&config_path)
                .expect("stat pulled primary")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        Config::load(&config_path).expect("pulled primary remains loadable");
        let _ = std::fs::remove_dir_all(directory);
        let _ = std::fs::remove_dir_all(remote_directory);
    }

    #[test]
    fn permission_repair_never_follows_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let directory = test_directory();
        std::fs::create_dir_all(directory.join("snippets.d")).expect("create snippets.d");
        let script = directory.join("script.sh");
        std::fs::write(&script, "#!/bin/sh\n").expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("make script executable");
        std::os::unix::fs::symlink(&script, directory.join("snippets.d/from-remote.toml"))
            .expect("create symlink");
        std::os::unix::fs::symlink(&script, directory.join("custom-primary.toml"))
            .expect("create custom primary symlink");

        restrict_library_permissions(&directory, "expansions.toml");
        restrict_library_permissions(&directory, "custom-primary.toml");

        let mode = std::fs::metadata(&script)
            .expect("stat script")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn library_path_allowlist_is_exact() {
        assert!(is_library_path("expansions.toml", "expansions.toml"));
        assert!(is_library_path(".gitignore", "expansions.toml"));
        assert!(is_library_path("snippets.d/work.toml", "expansions.toml"));
        assert!(!is_library_path(
            "snippets.d/nested/work.toml",
            "expansions.toml"
        ));
        assert!(!is_library_path("snippets.d/run.sh", "expansions.toml"));
        assert!(!is_library_path("portal-token", "expansions.toml"));
        assert!(!is_library_path("expansions.toml.bak", "expansions.toml"));
        assert!(is_library_path("team library.toml", "team library.toml"));
        assert!(!is_library_path("other.toml", "team library.toml"));
    }

    #[test]
    fn custom_primary_filename_is_staged_and_primary_symlinks_are_rejected() {
        let (directory, config_path) = prepare_repository();
        let custom_path = directory.join("team library.toml");
        std::fs::rename(&config_path, &custom_path).expect("rename primary config");
        init(&custom_path, None).expect("initialize custom primary library");
        assert_eq!(
            git_ok(&directory, &["ls-files", "--", "team library.toml"])
                .expect("list custom primary"),
            "team library.toml"
        );
        assert!(git_ok(&directory, &["ls-files", "--", "expansions.toml"])
            .expect("list canonical primary")
            .is_empty());

        let real_path = directory.join("real-config.toml");
        std::fs::rename(&custom_path, &real_path).expect("move primary behind symlink");
        std::os::unix::fs::symlink(&real_path, &custom_path).expect("symlink primary config");
        assert!(validate_library(&custom_path).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn sync_rejects_symlinked_library_directory_and_gitignore() {
        let (directory, config_path) = prepare_repository();
        let target_directory = directory.join("snippets-target");
        std::fs::create_dir(&target_directory).expect("create snippets target");
        std::os::unix::fs::symlink(&target_directory, directory.join("snippets.d"))
            .expect("symlink snippets directory");
        assert!(validate_library(&config_path).is_err());
        std::fs::remove_file(directory.join("snippets.d")).expect("remove snippets symlink");

        let target_file = directory.join("ignore-target");
        std::fs::write(&target_file, "*").expect("create ignore target");
        std::os::unix::fs::symlink(&target_file, directory.join(".gitignore"))
            .expect("symlink gitignore");
        assert!(validate_library(&config_path).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn custom_primary_filename_syncs_to_and_from_the_remote() {
        let (directory, default_path) = prepare_repository();
        let custom_path = directory.join("workstation-library.toml");
        std::fs::rename(&default_path, &custom_path).expect("rename primary config");
        let remote_directory = test_directory();
        std::fs::create_dir_all(&remote_directory).expect("create remote directory");
        git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
        let remote_url = remote_directory.display().to_string();
        init(&custom_path, Some(&remote_url)).expect("initialize custom primary library");
        assert!(sync(&custom_path).expect("push custom primary").pushed);

        std::fs::write(
            &custom_path,
            "[[expansion]]\ntrigger = \":custom\"\nreplacement = \"updated\"\n",
        )
        .expect("update custom primary");
        assert!(
            sync(&custom_path)
                .expect("sync custom primary change")
                .pushed
        );
        let remote_tip =
            git_ok(&remote_directory, &["rev-parse", "HEAD"]).expect("read bare remote tip");
        assert!(
            git_ok(&directory, &["ls-tree", "-r", "--name-only", &remote_tip])
                .expect("list synced custom tree")
                .lines()
                .any(|path| path == "workstation-library.toml")
        );
        let _ = std::fs::remove_dir_all(directory);
        let _ = std::fs::remove_dir_all(remote_directory);
    }

    #[test]
    fn outgoing_tree_modes_reject_a_symlink_at_an_allowlisted_path() {
        let (directory, config_path) = prepare_repository();
        let target = directory.join("target");
        std::fs::write(&target, "not the config").expect("write symlink target");
        std::fs::remove_file(&config_path).expect("remove primary config");
        std::os::unix::fs::symlink(&target, &config_path).expect("replace primary with symlink");
        git_ok(&directory, &["add", "-f", "--", "expansions.toml"])
            .expect("stage malicious primary symlink");
        git_ok(&directory, &["commit", "--quiet", "-m", "malicious mode"])
            .expect("commit malicious primary symlink");
        let error = verify_library_tree(&directory, "HEAD", "expansions.toml")
            .expect_err("outgoing tree must reject symlink modes");
        assert!(format!("{error:#}").contains("expansions.toml"));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn sync_lock_refuses_symlinks_without_changing_the_target() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let directory = test_directory();
        std::fs::create_dir_all(&directory).expect("create lock directory");
        let target = directory.join("unrelated-file");
        std::fs::write(&target, "leave this alone").expect("create target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644))
            .expect("make target readable");
        symlink(&target, directory.join(".wayexpand-sync.lock")).expect("create lock symlink");

        assert!(SyncLock::acquire(&directory).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"leave this alone");
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn sync_lock_is_private_and_regular() {
        use std::os::unix::fs::PermissionsExt;

        let directory = test_directory();
        std::fs::create_dir_all(&directory).expect("create lock directory");
        let lock = SyncLock::acquire(&directory).expect("acquire new sync lock");
        let metadata = lock.0.metadata().expect("stat lock descriptor");
        assert!(metadata.file_type().is_file());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        drop(lock);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn remote_query_failures_are_errors_not_a_missing_branch() {
        use std::os::unix::process::ExitStatusExt;
        let listing = |code: i32, stderr: &str| Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        };
        assert!(remote_branch_listed(&listing(0, "")).unwrap());
        assert!(!remote_branch_listed(&listing(2, "")).unwrap());
        let error = remote_branch_listed(&listing(
            128,
            "fatal: could not read from https://alice:topsecret@example.invalid/lib.git",
        ))
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("could not query the origin remote"),
            "{message}"
        );
        assert!(!message.contains("topsecret"), "{message}");
    }

    #[test]
    fn remote_reporting_redacts_credentials_and_diagnostic_urls() {
        assert_eq!(
            redact_remote_url("https://alice:topsecret@example.invalid/lib.git?token=private&ref=main#fragment-secret"),
            "https://example.invalid/lib.git?[REDACTED]#[REDACTED]"
        );
        assert_eq!(
            redact_remote_url("ssh://git@example.invalid/team/lib.git"),
            "ssh://example.invalid/team/lib.git"
        );
        // An unescaped `@` in a password must not leave part of it behind.
        assert_eq!(
            redact_remote_url("https://alice:p@ss@example.invalid/lib.git"),
            "https://example.invalid/lib.git"
        );
        // Query strings may contain arbitrary credential names, separators,
        // or encoded data. Status output redacts the whole query.
        assert_eq!(
            redact_remote_url(
                "https://store.example.invalid/lib.git?sv=2024&sig=abc%3D&X-Amz-Signature=def"
            ),
            "https://store.example.invalid/lib.git?[REDACTED]"
        );
        assert_eq!(
            redact_remote_url("https://store.example.invalid/lib.git?%74oken=private&ref=main"),
            "https://store.example.invalid/lib.git?[REDACTED]"
        );
        assert_eq!(
            redact_remote_url("https://store.example.invalid/lib.git?%ZZ=private&ref=main"),
            "https://store.example.invalid/lib.git?[REDACTED]"
        );
        assert_eq!(
            redact_remote_url("https://store.example.invalid/lib.git?custom=private;token=secret"),
            "https://store.example.invalid/lib.git?[REDACTED]"
        );
        let diagnostic = redact_git_diagnostic(
            "fatal: https://alice:topsecret@example.invalid/lib.git?password=hidden failed\n",
        );
        assert!(!diagnostic.contains("topsecret"));
        assert!(!diagnostic.contains("hidden"));
        assert!(diagnostic.contains("example.invalid/lib.git"));
        let localized = redact_git_diagnostic(
            "fatal: Konnte nicht von »https://alice:topsecret@example.invalid/lib.git« lesen\n",
        );
        assert!(!localized.contains("topsecret"));
        assert!(localized.contains("»https://example.invalid/lib.git«"));
    }

    #[test]
    fn origin_status_never_returns_embedded_credentials() {
        let (directory, config_path) = prepare_repository();
        git_ok(
            &directory,
            &[
                "remote",
                "add",
                "origin",
                "https://user:credential-secret@example.invalid/library.git?access_token=query-secret",
            ],
        )
        .expect("add credential-bearing origin");
        let shown = remote(&directory)
            .expect("read remote")
            .expect("origin exists");
        assert_eq!(shown, "https://example.invalid/library.git?[REDACTED]");
        let status = status(&config_path).expect("format status");
        assert!(!status.contains("credential-secret"));
        assert!(!status.contains("query-secret"));
        assert!(status.contains("example.invalid/library.git"));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn init_adds_origin_when_another_remote_is_already_configured() {
        let (directory, config_path) = prepare_repository();
        git_ok(
            &directory,
            &[
                "remote",
                "add",
                "backup",
                "ssh://example.invalid/backup.git",
            ],
        )
        .expect("configure backup remote");

        init(&config_path, Some("ssh://example.invalid/origin.git"))
            .expect("configure the synchronization remote");

        assert_eq!(
            remote(&directory).expect("read origin remote"),
            Some("ssh://example.invalid/origin.git".into())
        );
        assert_eq!(
            git_ok(&directory, &["remote", "get-url", "backup"]).expect("read backup remote"),
            "ssh://example.invalid/backup.git"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn git_never_inherits_a_redirected_repository() {
        let command = git_command(Path::new("/library"), &["status"]);
        let envs: std::collections::HashMap<_, _> = command.get_envs().collect();
        for variable in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
        ] {
            assert_eq!(
                envs.get(std::ffi::OsStr::new(variable)),
                Some(&None),
                "{variable} must be removed"
            );
        }
        assert_eq!(
            envs.get(std::ffi::OsStr::new("GIT_TERMINAL_PROMPT")),
            Some(&Some(std::ffi::OsStr::new("0")))
        );
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["-C", "/library", "status"]);
        // The list is git's own; keep it in step when git is available.
        if let Ok(output) = Command::new("git")
            .args(["rev-parse", "--local-env-vars"])
            .output()
        {
            if output.status.success() {
                for variable in String::from_utf8_lossy(&output.stdout).lines() {
                    assert!(
                        GIT_LOCAL_ENVIRONMENT.contains(&variable),
                        "git reports {variable} as repository-local"
                    );
                }
            }
        }
    }

    /// A library synced once to a new bare remote.
    fn synced_library() -> (PathBuf, PathBuf, PathBuf) {
        let (directory, config_path) = prepare_repository();
        let remote_directory = test_directory();
        std::fs::create_dir_all(&remote_directory).expect("create remote directory");
        git_ok(&remote_directory, &["init", "--quiet", "--bare"]).expect("init bare remote");
        let remote_url = remote_directory.display().to_string();
        init(&config_path, Some(&remote_url)).expect("initialize library");
        assert!(sync(&config_path).expect("initial sync").pushed);
        (directory, config_path, remote_directory)
    }

    fn commit_private_file(directory: &Path) {
        std::fs::write(directory.join("private.txt"), "secret").expect("write private file");
        git_ok(directory, &["add", "--force", "private.txt"]).expect("stage private file");
        git_ok(directory, &["commit", "--quiet", "-m", "private"]).expect("commit private file");
    }

    /// Two commits that leave no trace in the tree, only in the history.
    fn commit_and_remove_private_file(directory: &Path) {
        commit_private_file(directory);
        git_ok(directory, &["rm", "--quiet", "private.txt"]).expect("remove private file");
        git_ok(directory, &["commit", "--quiet", "-m", "removed"]).expect("commit removal");
    }

    fn remove(directories: [&Path; 2]) {
        for directory in directories {
            let _ = std::fs::remove_dir_all(directory);
        }
    }

    /// Another Git command may move FETCH_HEAD while the result is validated.
    #[test]
    fn a_moved_fetch_head_does_not_hide_outgoing_history() {
        let (directory, config_path, remote_directory) = synced_library();
        let published = git_ok(&remote_directory, &["rev-parse", "HEAD"]).unwrap();
        commit_and_remove_private_file(&directory);
        let move_fetch_head = |_: &Path, staged: Option<&Path>| {
            if staged.is_some() {
                let tip = git_ok(&directory, &["rev-parse", "HEAD"])?;
                std::fs::write(directory.join(".git/FETCH_HEAD"), format!("{tip}\t\tx\n"))?;
            }
            Ok(())
        };
        let result = sync_with_layer_check(&config_path, false, None, &move_fetch_head, &|_| ());
        assert_eq!(
            git_ok(&remote_directory, &["rev-parse", "HEAD"]).unwrap(),
            published
        );
        assert!(format!("{:#}", result.unwrap_err()).contains("private.txt"));
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn only_the_validated_commit_is_pushed() {
        let (directory, config_path, remote_directory) = synced_library();
        std::fs::write(
            &config_path,
            "[[expansion]]\ntrigger = \";new\"\nreplacement = \"ok\"\n",
        )
        .unwrap();
        let validated = std::cell::RefCell::new(String::new());
        let commit_meanwhile = |step: SyncStep| {
            if step != SyncStep::BeforePush {
                return;
            }
            *validated.borrow_mut() = git_ok(&directory, &["rev-parse", "HEAD"]).unwrap();
            commit_private_file(&directory);
        };
        let report =
            sync_with_layer_check(&config_path, false, None, &|_, _| Ok(()), &commit_meanwhile)
                .unwrap();
        assert!(report.pushed && report.newer_local_commits);
        assert_eq!(
            git_ok(&remote_directory, &["rev-parse", "HEAD"]).unwrap(),
            *validated.borrow(),
            "a commit made after validation must not be published"
        );
        assert!(directory.join("private.txt").exists());
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn another_writer_between_fetch_and_push_is_not_overwritten() {
        let (directory, config_path, remote_directory) = synced_library();
        std::fs::write(
            &config_path,
            "[[expansion]]\ntrigger = \";new\"\nreplacement = \"ok\"\n",
        )
        .unwrap();
        let theirs = std::cell::RefCell::new(String::new());
        let layer = "[[expansion]]\ntrigger = \";team\"\nreplacement = \"ok\"\n";
        let push_meanwhile = |step: SyncStep| {
            if step != SyncStep::BeforePush {
                return;
            }
            push_from_another_clone(
                &remote_directory.display().to_string(),
                &[("snippets.d/team.toml", layer, false)],
            );
            *theirs.borrow_mut() = git_ok(&remote_directory, &["rev-parse", "HEAD"]).unwrap();
        };
        sync_with_layer_check(&config_path, false, None, &|_, _| Ok(()), &push_meanwhile)
            .expect_err("the remote moved on");
        assert_eq!(
            git_ok(&remote_directory, &["rev-parse", "HEAD"]).unwrap(),
            *theirs.borrow()
        );
        // The next sync combines both.
        let report = sync(&config_path).expect("sync again");
        assert!(report.pulled && report.pushed);
        assert!(directory.join("snippets.d/team.toml").exists());
        remove([&directory, &remote_directory]);
    }

    /// Git shows a replaced object in listings but pushes the original.
    #[test]
    fn replace_refs_do_not_hide_outgoing_history() {
        let (directory, config_path, remote_directory) = synced_library();
        let published = git_ok(&remote_directory, &["rev-parse", "HEAD"]).unwrap();
        commit_and_remove_private_file(&directory);
        let clean = git_ok(
            &directory,
            &[
                "commit-tree",
                "-p",
                &published,
                "-m",
                "clean",
                "HEAD^{tree}",
            ],
        )
        .unwrap();
        let private = git_ok(&directory, &["rev-parse", "HEAD^"]).unwrap();
        git_ok(&directory, &["replace", &private, &clean]).unwrap();
        let error = sync(&config_path).expect_err("private history is refused");
        assert!(format!("{error:#}").contains("private.txt"), "{error:#}");
        assert_eq!(
            git_ok(&remote_directory, &["rev-parse", "HEAD"]).unwrap(),
            published
        );
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn only_the_library_branch_is_pushed() {
        let (directory, config_path, remote_directory) = synced_library();
        git_ok(&directory, &["config", "push.followTags", "true"]).unwrap();
        git_ok(&directory, &["tag", "-a", "-m", "private note", "mine"]).unwrap();
        sync(&config_path).expect("sync");
        assert_eq!(git_ok(&remote_directory, &["tag", "--list"]).unwrap(), "");
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn a_remote_branch_that_only_ends_in_the_same_name_is_another_branch() {
        let (directory, config_path, remote_directory) = synced_library();
        let branch = git_ok(&directory, &["symbolic-ref", "--short", "HEAD"]).unwrap();
        let other = format!("refs/heads/team/{branch}");
        let own = format!("refs/heads/{branch}");
        git_ok(&remote_directory, &["update-ref", &other, &own]).unwrap();
        git_ok(&remote_directory, &["update-ref", "-d", &own]).unwrap();
        assert!(sync(&config_path).expect("creates its own branch").pushed);
        git_ok(&remote_directory, &["rev-parse", "--verify", &own]).unwrap();
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn an_undecided_ancestry_check_is_an_error() {
        let (directory, config_path) = prepare_repository();
        init(&config_path, None).expect("initialize library");
        let tip = commit_id(&directory, "HEAD").unwrap();
        let other = git_ok(&directory, &["commit-tree", "-m", "other", "HEAD^{tree}"]).unwrap();
        assert!(is_ancestor(&directory, &tip, &tip).unwrap());
        assert!(!is_ancestor(&directory, &other, &tip).unwrap());
        assert!(is_ancestor(&directory, &"1".repeat(40), &tip).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn a_library_not_on_a_branch_is_refused() {
        let (directory, config_path, remote_directory) = synced_library();
        git_ok(&directory, &["checkout", "--quiet", "--detach"]).unwrap();
        let error = sync(&config_path).expect_err("nothing to push to");
        assert!(format!("{error:#}").contains("not on a Git branch"));
        remove([&directory, &remote_directory]);
    }

    fn bare_copy(of: &Path) -> PathBuf {
        let copy = test_directory();
        std::fs::create_dir_all(&copy).unwrap();
        git_ok(&copy, &["init", "--quiet", "--bare"]).unwrap();
        git_ok(
            of,
            &["push", "--quiet", "--mirror", &copy.display().to_string()],
        )
        .unwrap();
        copy
    }

    fn tip(repository: &Path) -> String {
        git_ok(repository, &["rev-parse", "HEAD"]).unwrap()
    }

    fn sync_at(config_path: &Path, at: &dyn Fn(SyncStep)) -> Result<SyncReport> {
        sync_with_layer_check(config_path, false, None, &|_, _| Ok(()), at)
    }

    const EDITED: &str = "[[expansion]]\ntrigger = \";mine\"\nreplacement = \"ok\"\n";
    const TEAM: &str = "[[expansion]]\ntrigger = \";team\"\nreplacement = \"ok\"\n";

    /// A synced library whose remote has since gained `snippets.d/team.toml`.
    fn library_with_a_pending_pull() -> (PathBuf, PathBuf, PathBuf) {
        let (directory, config_path, remote_directory) = synced_library();
        push_from_another_clone(
            &remote_directory.display().to_string(),
            &[("snippets.d/team.toml", TEAM, false)],
        );
        (directory, config_path, remote_directory)
    }

    /// The history missing from the publishing address is what must be checked,
    /// and the reading address may already have it.
    #[test]
    fn a_separate_push_address_does_not_receive_unchecked_history() {
        let (directory, config_path, reads) = synced_library();
        let publishes = bare_copy(&reads);
        let clean = tip(&publishes);
        commit_and_remove_private_file(&directory);
        git_ok(&directory, &["push", "--quiet", "origin", "HEAD"]).unwrap();
        let url = publishes.display().to_string();
        git_ok(&directory, &["config", "remote.origin.pushurl", &url]).unwrap();
        let before = tip(&directory);

        let error = sync(&config_path).expect_err("the addresses differ");
        assert!(
            format!("{error:#}").contains("not the same at both"),
            "{error:#}"
        );
        assert_eq!(tip(&publishes), clean);
        assert_eq!(tip(&directory), before);

        // The same through a rewrite rule that applies to pushes only.
        git_ok(&directory, &["config", "--unset", "remote.origin.pushurl"]).unwrap();
        let rule = format!("url.{url}.pushInsteadOf");
        git_ok(&directory, &["config", &rule, &reads.display().to_string()]).unwrap();
        sync(&config_path).expect_err("the addresses still differ");
        assert_eq!(tip(&publishes), clean);
        remove([&directory, &reads]);
        remove([&publishes, &publishes]);
    }

    #[test]
    fn one_repository_under_two_addresses_still_syncs() {
        let (directory, config_path, remote_directory) = library_with_a_pending_pull();
        std::fs::write(&config_path, EDITED).unwrap();
        let url = format!("file://{}", remote_directory.display());
        git_ok(&directory, &["remote", "set-url", "--push", "origin", &url]).unwrap();
        let report = sync(&config_path).expect("sync");
        assert!(report.pulled && report.pushed && report.upstream_recorded);
        assert_eq!(report.remote.as_deref(), Some(&*url), "where it published");
        assert_eq!(tip(&remote_directory), tip(&directory));
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn several_push_addresses_are_refused() {
        let (directory, config_path, remote_directory) = synced_library();
        let second = bare_copy(&remote_directory);
        std::fs::write(&config_path, EDITED).unwrap();
        let published = tip(&remote_directory);
        for url in [&remote_directory, &second] {
            let url = url.display().to_string();
            git_ok(
                &directory,
                &["config", "--add", "remote.origin.pushurl", &url],
            )
            .unwrap();
        }
        let error = sync(&config_path).expect_err("ambiguous");
        assert!(format!("{error:#}").contains("more than one address"));
        assert_eq!(tip(&remote_directory), published);
        assert_eq!(tip(&second), published);
        remove([&directory, &remote_directory]);
        remove([&second, &second]);
    }

    #[test]
    fn rewritten_addresses_are_resolved_once() {
        let (directory, config_path, remote_directory) = synced_library();
        let other = bare_copy(&remote_directory);
        let published = tip(&other);
        let real = remote_directory.display().to_string();
        git_ok(&directory, &["remote", "set-url", "origin", "team:library"]).unwrap();
        let rule = format!("url.{real}.insteadOf");
        git_ok(&directory, &["config", &rule, "team:library"]).unwrap();
        // Git rewrites an address once; this one must not apply on top.
        let rule = format!("url.{}.insteadOf", other.display());
        git_ok(&directory, &["config", &rule, &real]).unwrap();
        std::fs::write(&config_path, EDITED).unwrap();
        assert!(sync(&config_path).expect("sync").pushed);
        assert_eq!(tip(&remote_directory), tip(&directory));
        assert_eq!(tip(&other), published);
        remove([&directory, &remote_directory]);
        remove([&other, &other]);
    }

    #[test]
    fn changing_origin_during_a_sync_does_not_redirect_it() {
        let (directory, config_path, remote_directory) = synced_library();
        let other = bare_copy(&remote_directory);
        let published = tip(&other);
        std::fs::write(&config_path, EDITED).unwrap();
        let redirect = |step| {
            if step == SyncStep::BeforePush {
                let url = other.display().to_string();
                git_ok(&directory, &["remote", "set-url", "origin", &url]).unwrap();
            }
        };
        assert!(sync_at(&config_path, &redirect).expect("sync").pushed);
        assert_eq!(tip(&other), published);
        assert_eq!(tip(&remote_directory), tip(&directory));
        remove([&directory, &remote_directory]);
        remove([&other, &other]);
    }

    /// The remote's branch may be moved back after the check; the history it
    /// then lacks was not looked at.
    #[test]
    fn a_remote_branch_moved_back_after_the_check_is_not_pushed_to() {
        let (directory, config_path, remote_directory) = synced_library();
        let first = tip(&remote_directory);
        std::fs::write(&config_path, EDITED).unwrap();
        sync(&config_path).unwrap();
        std::fs::write(&config_path, EDITED.replace("mine", "more")).unwrap();
        let rewind = |step| {
            if step == SyncStep::BeforePush {
                git_ok(&remote_directory, &["update-ref", "HEAD", &first]).unwrap();
            }
        };
        sync_at(&config_path, &rewind).expect_err("the remote moved");
        assert_eq!(tip(&remote_directory), first);
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn remote_credentials_stay_out_of_arguments_and_errors() {
        let (directory, config_path) = prepare_repository();
        // Nothing listens there, so Git fails and reports the address.
        let url = "http://alice:topsecret@127.0.0.1:1/library.git?token=hidden";
        init(&config_path, Some(url)).unwrap();
        let target = SyncTarget::pin(&directory).unwrap();
        assert!(target.config.iter().any(|(_, value)| value == url));
        assert_eq!(target.shown, "http://127.0.0.1:1/library.git?[REDACTED]");
        let mut command = git_command(&directory, &["fetch", PINNED_FETCH]);
        configure_library_git(&mut command, &target.config);
        assert!(!command
            .get_args()
            .any(|arg| arg.to_string_lossy().contains("topsecret")));
        let error = format!("{:#}", sync(&config_path).expect_err("unreachable"));
        assert!(!error.contains("topsecret"), "{error}");
        assert!(!error.contains("hidden"), "{error}");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn grafts_do_not_hide_outgoing_history() {
        let (directory, config_path, remote_directory) = synced_library();
        let published = tip(&remote_directory);
        commit_and_remove_private_file(&directory);
        std::fs::create_dir_all(directory.join(".git/info")).unwrap();
        let graft = format!("{} {published}\n", tip(&directory));
        std::fs::write(directory.join(".git/info/grafts"), graft).unwrap();
        let error = sync(&config_path).expect_err("private history is refused");
        assert!(format!("{error:#}").contains("private.txt"), "{error:#}");
        assert_eq!(tip(&remote_directory), published);
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn a_shallow_history_is_not_published() {
        let (directory, config_path, remote_directory) = synced_library();
        let empty = test_directory();
        std::fs::create_dir_all(&empty).unwrap();
        git_ok(&empty, &["init", "--quiet", "--bare"]).unwrap();
        // What a depth-1 clone records: the tip's parents are not here.
        std::fs::write(
            directory.join(".git/shallow"),
            format!("{}\n", tip(&directory)),
        )
        .unwrap();
        // Nothing below the boundary is published here, so this is fine.
        std::fs::write(&config_path, EDITED).unwrap();
        assert!(sync(&config_path).expect("sync").pushed);
        let url = empty.display().to_string();
        git_ok(&directory, &["remote", "set-url", "origin", &url]).unwrap();
        let error = sync(&config_path).expect_err("history is missing");
        assert!(format!("{error:#}").contains("shallow clone"), "{error:#}");
        remove([&directory, &remote_directory]);
        remove([&empty, &empty]);
    }

    #[test]
    fn refused_outgoing_history_leaves_the_live_library_alone() {
        let (directory, config_path, remote_directory) = library_with_a_pending_pull();
        let published = tip(&remote_directory);
        commit_and_remove_private_file(&directory);
        let before = tip(&directory);
        let error = sync(&config_path).expect_err("private history is refused");
        assert!(format!("{error:#}").contains("private.txt"), "{error:#}");
        assert_eq!(tip(&directory), before);
        assert!(!directory.join("snippets.d/team.toml").exists());
        assert_eq!(tip(&remote_directory), published);
        remove([&directory, &remote_directory]);
    }

    /// Runs `act` just before the library moves and expects the sync to stop
    /// without publishing or pulling anything.
    fn stopped_by(act: &dyn Fn(&Path, &Path)) -> (PathBuf, PathBuf, PathBuf) {
        let (directory, config_path, remote_directory) = library_with_a_pending_pull();
        let published = tip(&remote_directory);
        let interfere = |step| {
            if step == SyncStep::BeforeAdvance {
                act(&directory, &config_path);
            }
        };
        let error = sync_at(&config_path, &interfere).expect_err("the library changed");
        assert!(
            format!("{error:#}").contains("changed while syncing"),
            "{error:#}"
        );
        assert_eq!(tip(&remote_directory), published);
        assert!(!directory.join("snippets.d/team.toml").exists());
        (directory, config_path, remote_directory)
    }

    /// The other branch is at the same commit, so only its name tells that the
    /// wrong one would move.
    #[test]
    fn a_checkout_just_before_the_library_moves_is_left_alone() {
        let (directory, _, remote_directory) = stopped_by(&|directory, _| {
            git_ok(directory, &["checkout", "--quiet", "-b", "other"]).unwrap();
        });
        assert_eq!(current_branch(&directory).unwrap(), "refs/heads/other");
        let tips = git_ok(
            &directory,
            &["for-each-ref", "--format=%(objectname)", "refs/heads"],
        )
        .unwrap();
        let tips: std::collections::HashSet<&str> = tips.lines().collect();
        assert_eq!(tips.len(), 1, "neither branch moved");
        assert_eq!(git_ok(&directory, &["status", "--porcelain"]).unwrap(), "");
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn a_commit_just_before_the_library_moves_is_kept() {
        let (directory, _, remote_directory) = stopped_by(&|directory, _| {
            commit_private_file(directory);
        });
        assert!(directory.join("private.txt").exists());
        assert_eq!(
            git_ok(&directory, &["log", "-1", "--format=%s"]).unwrap(),
            "private"
        );
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn a_reset_just_before_the_library_moves_is_kept() {
        let chosen = std::cell::RefCell::new(String::new());
        let (directory, _, remote_directory) = stopped_by(&|directory, _| {
            let other = git_ok(directory, &["commit-tree", "-m", "other", "HEAD^{tree}"]).unwrap();
            git_ok(directory, &["reset", "--quiet", "--hard", &other]).unwrap();
            *chosen.borrow_mut() = other;
        });
        assert_eq!(tip(&directory), *chosen.borrow());
        remove([&directory, &remote_directory]);
    }

    /// A file the pull would add, saved by the user first.
    #[test]
    fn a_file_saved_just_before_the_library_moves_is_not_overwritten() {
        for staged in [false, true] {
            let (directory, config_path, remote_directory) = library_with_a_pending_pull();
            let before = tip(&directory);
            let own = directory.join("snippets.d/team.toml");
            let save = |step| {
                if step == SyncStep::BranchHeld {
                    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
                    std::fs::write(&own, EDITED).unwrap();
                    if staged {
                        git_ok(&directory, &["add", "snippets.d/team.toml"]).unwrap();
                    }
                }
            };
            sync_at(&config_path, &save).expect_err("the file is in the way");
            assert_eq!(std::fs::read_to_string(&own).unwrap(), EDITED);
            assert_eq!(tip(&directory), before);
            remove([&directory, &remote_directory]);
        }
    }

    /// While the library moves, other programs' changes to its branch fail
    /// instead of being mixed into it; files they save stay.
    #[test]
    fn git_refuses_other_changes_while_the_library_moves() {
        let (directory, config_path, remote_directory) = library_with_a_pending_pull();
        git_ok(&directory, &["branch", "other"]).unwrap();
        let before = tip(&directory);
        let linked = test_directory();
        let path = linked.display().to_string();
        git_ok(&directory, &["worktree", "add", "--quiet", &path, "other"]).unwrap();
        let interfere = |step| {
            if matches!(step, SyncStep::BranchHeld | SyncStep::FilesUpdated) {
                git_ok(&directory, &["symbolic-ref", "HEAD", "refs/heads/x"]).unwrap_err();
                git_ok(&directory, &["checkout", "--quiet", "-b", "y"]).unwrap_err();
                git_ok(
                    &directory,
                    &["commit", "--quiet", "--allow-empty", "-m", "mine"],
                )
                .unwrap_err();
                git_ok(&directory, &["reset", "--quiet", "--soft", &before]).unwrap_err();
            }
            if step == SyncStep::FilesUpdated {
                std::fs::write(&config_path, EDITED).unwrap();
            }
        };
        let report = sync_at(&config_path, &interfere).expect("sync");
        assert!(report.pulled && report.pushed && !report.newer_local_commits);
        assert_eq!(tip(&directory), tip(&remote_directory));
        assert_eq!(tip(&linked), before, "an unrelated worktree did not move");
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), EDITED);
        assert!(directory.join("snippets.d/team.toml").exists());
        // No lock is left behind, and the edit goes out with the next sync.
        assert!(sync(&config_path).expect("sync again").committed);
        remove([&directory, &remote_directory]);
        remove([&linked, &linked]);
    }

    #[test]
    fn a_push_that_succeeded_is_reported_even_if_the_upstream_is_not_recorded() {
        let (directory, config_path, remote_directory) = synced_library();
        std::fs::write(&config_path, EDITED).unwrap();
        let lock = directory.join(".git/config.lock");
        let hold = |step| {
            if step == SyncStep::BeforePush {
                std::fs::write(&lock, "").unwrap();
            }
        };
        let report = sync_at(&config_path, &hold).expect("published");
        assert!(report.pushed && !report.upstream_recorded);
        assert_eq!(tip(&remote_directory), tip(&directory));
        remove([&directory, &remote_directory]);
    }

    #[test]
    fn a_failed_push_says_that_the_pull_took_effect() {
        let (directory, config_path, remote_directory) = library_with_a_pending_pull();
        std::fs::write(&config_path, EDITED).unwrap();
        let gone = |step| {
            if step == SyncStep::BeforePush {
                std::fs::remove_dir_all(&remote_directory).unwrap();
            }
        };
        let error = sync_at(&config_path, &gone).expect_err("the remote is gone");
        assert!(format!("{error:#}").contains("remote changes are in your library"));
        assert!(directory.join("snippets.d/team.toml").exists());
        remove([&directory, &remote_directory]);
    }
}
