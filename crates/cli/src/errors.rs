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
        // Keep the cause chain ("creating backup X: File exists").
        // `to_string()` kept only the outermost context, so every
        // `.context(...)` failure lost the part that explained it.
        classified_error(CliErrorKind::Operational, cause_chain(&error))
    }
}

/// The error and its causes joined with ": ", like `{:#}`, except that a
/// cause the message already ends with (after ": ") is not repeated. Error types whose
/// message embeds their source (`#[error("...: {0}")]` with `#[from]`)
/// otherwise print every cause twice.
fn cause_chain(error: &Error) -> String {
    let mut message = String::new();
    for cause in error.chain() {
        let text = cause.to_string();
        if message.is_empty() {
            message = text;
        } else if !message.ends_with(&format!(": {text}")) {
            message.push_str(": ");
            message.push_str(&text);
        }
    }
    message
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

/// Load `path` as the daemon serves it, through the shared
/// [`wayexpand_core::EffectiveLibrary`] loader: the daemon's rule for when
/// the standard layers apply, a read-only primary load, the layered merge
/// and administrator policy. Commands that look up or preview a trigger must
/// use this, or a snippet from a layer is reported as missing although the
/// daemon expands it.
pub(crate) fn load_effective_config(path: &Path) -> Result<wayexpand_core::Config> {
    use wayexpand_core::EffectiveLibraryError;
    wayexpand_core::EffectiveLibrary::load(path)
        .map(|library| library.config)
        .map_err(|error| match error {
            // Keeps the typed exit code of a primary configuration error.
            EffectiveLibraryError::Primary(error) => config_load_error(path, error),
            other => config_error(other.safe_summary()),
        })
}

#[cfg(test)]
mod tests {
    use super::{cause_chain, is_closed_stdout_panic};

    /// Shaped like `#[error("could not load: {0}")] Load(#[from] io::Error)`.
    #[derive(Debug)]
    struct Embedding(std::io::Error);

    impl std::fmt::Display for Embedding {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "could not load: {}", self.0)
        }
    }

    impl std::error::Error for Embedding {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    #[test]
    fn a_cause_the_message_already_includes_is_not_repeated() {
        let error = anyhow::Error::new(Embedding(std::io::Error::other("disk full")))
            .context("importing x");
        assert_eq!(
            cause_chain(&error),
            "importing x: could not load: disk full"
        );
    }

    #[test]
    fn a_cause_that_only_shares_words_is_kept() {
        let error = anyhow::Error::new(std::io::Error::other("full")).context("disk full");
        assert_eq!(cause_chain(&error), "disk full: full");
    }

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
