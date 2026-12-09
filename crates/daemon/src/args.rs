//! Command-line and environment argument parsing.

use crate::*;

/// `(config path, source, backend, allow evdev sensitive fields, use fleet,
/// terminal apps only, control-only runtime)`.
pub(crate) type DaemonArgs = (
    PathBuf,
    Option<String>,
    Option<String>,
    bool,
    bool,
    bool,
    bool,
);

pub(crate) fn parse_args() -> Result<DaemonArgs> {
    let env_path = env::var_os("WAYEXPAND_CONFIG").map(PathBuf::from);
    let mut path = env_path.clone();
    let mut explicit_path = env_path.is_some();
    // A per-unit systemd drop-in uses an empty value to clear an older
    // explicit backend choice when switching back to automatic selection.
    let mut backend = env::var("WAYEXPAND_BACKEND")
        .ok()
        .filter(|backend| !backend.is_empty());
    let mut source = env::var("WAYEXPAND_SOURCE").ok();
    let mut control_only = source.as_deref() == Some("control");
    let mut allow_evdev_sensitive_fields = false;
    // Set by the systemd drop-in that `wayexpand setup --terminals` writes,
    // so the unit's ExecStart (whose binary path differs between user and
    // packaged installs) never needs overriding.
    let mut terminal_apps_only = env::var("WAYEXPAND_TERMINAL_APPS_ONLY")
        .is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "yes"));
    // A path argument overrides WAYEXPAND_CONFIG, as it does for the CLI;
    // only a second path argument is an error.
    let mut path_argument = false;
    for argument in env::args().skip(1) {
        if let Some(value) = argument.strip_prefix("--backend=") {
            backend = Some(value.to_string());
        } else if let Some(value) = argument.strip_prefix("--source=") {
            source = Some(value.to_string());
            control_only = value == "control";
        } else if argument == "--allow-evdev-sensitive-fields" {
            allow_evdev_sensitive_fields = true;
        } else if argument == "--terminal-apps-only" {
            terminal_apps_only = true;
        } else if matches!(argument.as_str(), "--help" | "-h") {
            println!("wayexpand-daemon {}\nusage: wayexpand-daemon [--source=stdin|control|input-method|evdev] [--backend=none|wlroots|libei|uinput] [--allow-evdev-sensitive-fields] [--terminal-apps-only] [config]", build_info::VERSION);
            std::process::exit(0);
        } else if matches!(argument.as_str(), "--version" | "-V") {
            println!(
                "wayexpand-daemon {} (commit {})",
                build_info::VERSION,
                build_info::COMMIT
            );
            std::process::exit(0);
        } else if argument.starts_with('-') {
            anyhow::bail!("unknown option {argument:?}; try --help");
        } else if path_argument {
            anyhow::bail!("multiple configuration paths supplied");
        } else {
            path = Some(PathBuf::from(argument));
            path_argument = true;
            explicit_path = true;
        }
    }
    Ok((
        path.unwrap_or_else(default_config_path),
        source,
        backend,
        allow_evdev_sensitive_fields,
        !explicit_path,
        terminal_apps_only,
        control_only,
    ))
}
