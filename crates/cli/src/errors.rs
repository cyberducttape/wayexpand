//! Error classification: typed CLI error categories and their stable exit codes.

use crate::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CliErrorKind {
    Usage,
    Config,
    Daemon,
    Operational,
    Health(u8),
}

#[derive(Debug)]
pub(crate) struct CliError {
    kind: CliErrorKind,
    message: String,
}

pub(crate) fn classified_error(kind: CliErrorKind, message: impl Into<String>) -> Error {
    Error::new(CliError {
        kind,
        message: message.into(),
    })
}

/// Map a configuration load failure to a CLI error. A missing file is the
/// usual first-run state, so it gets an actionable message naming the path
/// the user (or the default) chose; everything else goes through
/// `safe_summary` so snippet content never reaches the terminal.
pub(crate) fn config_load_error(path: &Path, error: wayexpand_core::ConfigError) -> Error {
    if let wayexpand_core::ConfigError::Read { source, .. } = &error {
        if source.kind() == io::ErrorKind::NotFound {
            return config_error(format!(
                "no configuration file at {}; create one with `wayexpand-gui` or `wayexpand-ui`",
                path.display()
            ));
        }
    }
    config_error(format!("configuration invalid: {}", error.safe_summary()))
}

pub(crate) fn usage_error(message: impl Into<String>) -> Error {
    classified_error(CliErrorKind::Usage, message)
}

pub(crate) fn config_error(message: impl Into<String>) -> Error {
    classified_error(CliErrorKind::Config, message)
}

pub(crate) fn daemon_error(message: impl Into<String>) -> Error {
    classified_error(CliErrorKind::Daemon, message)
}

pub(crate) fn exit_code_for(error: &anyhow::Error) -> i32 {
    match error.downcast_ref::<CliError>().map(|error| error.kind) {
        Some(CliErrorKind::Usage) => EXIT_USAGE,
        Some(CliErrorKind::Config) => EXIT_CONFIG,
        Some(CliErrorKind::Daemon) => EXIT_DAEMON,
        Some(CliErrorKind::Operational) | None => 1,
        Some(CliErrorKind::Health(code)) => i32::from(code),
    }
}

pub(crate) fn normalize_error(error: Error) -> Error {
    if error.downcast_ref::<CliError>().is_some() {
        error
    } else {
        // `{:#}` keeps the cause chain ("creating backup X: File exists").
        // `to_string()` kept only the outermost context, so every
        // `.context(...)` failure lost the part that explained it.
        classified_error(CliErrorKind::Operational, format!("{error:#}"))
    }
}

/// Make `wayexpand doctor | head` end with the documented I/O exit code
/// instead of a panic (exit 101). Rust ignores SIGPIPE, so `println!` panics
/// once the reader closes stdout. Restoring SIGPIPE is not an option: the
/// CLI relies on EPIPE when a git child closes its stdin early.
pub(crate) fn exit_quietly_when_stdout_closes() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied());
        if message.is_some_and(is_closed_stdout_panic) {
            std::process::exit(1);
        }
        default_hook(info);
    }));
}

fn is_closed_stdout_panic(message: &str) -> bool {
    // The errno suffix is locale-independent, unlike the strerror text.
    message.starts_with("failed printing to stdout")
        && message.ends_with(&format!("(os error {})", libc::EPIPE))
}

impl std::fmt::Display for CliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message.fmt(formatter)
    }
}

impl std::error::Error for CliError {}

/// Load `path` as the daemon serves it. For the default library that is the
/// primary file with the standard snippet layers (`snippets.d`, organization
/// snippets, installed packs) merged on top and administrator policy
/// applied; another path is a standalone library and loads on its own.
/// Commands that look up or preview a trigger must use this, or a snippet
/// from a layer is reported as missing although the daemon expands it.
pub(crate) fn load_effective_config(path: &Path) -> Result<wayexpand_core::Config> {
    let loaded = wayexpand_core::Config::load_versioned(path)
        .map_err(|error| config_load_error(path, error))?;
    if path != wayexpand_core::default_config_path() {
        return Ok(loaded.config);
    }
    let policy = crate::doctor::policy::load_policy()?;
    let source = loaded.source().to_owned();
    let mut config = wayexpand_core::FleetConfig::load_standard_with_base_source_and_policy(
        loaded.config,
        &source,
        &policy,
    )
    .map_err(|error| {
        config_error(format!(
            "fleet configuration invalid: {}",
            error.safe_summary()
        ))
    })?
    .config;
    config
        .apply_administrator_policy(&policy)
        .map_err(|error| {
            config_error(format!(
                "organization policy rejects configuration: {}",
                error.safe_summary()
            ))
        })?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::is_closed_stdout_panic;

    #[test]
    fn only_a_closed_stdout_is_treated_as_a_quiet_exit() {
        assert!(is_closed_stdout_panic(
            "failed printing to stdout: Broken pipe (os error 32)"
        ));
        assert!(!is_closed_stdout_panic(
            "failed printing to stdout: No space left on device (os error 28)"
        ));
        assert!(!is_closed_stdout_panic(
            "failed printing to stderr: Broken pipe (os error 32)"
        ));
        assert!(!is_closed_stdout_panic("index out of bounds"));
    }
}
