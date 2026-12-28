//! `wayexpand doctor`: read-only diagnostics, human and JSON output.

pub(crate) mod backends;
pub(crate) mod broker;
pub(crate) mod certification;
pub(crate) mod files;
pub(crate) mod gnome;
pub(crate) mod json;
pub(crate) mod live_certification;
pub(crate) mod policy;
pub(crate) mod security;
pub(crate) mod status;
pub(crate) mod support;

/// Whether `fcitx5_direct_commit` is on in the configuration the daemon
/// serves. Settings are resolved across the primary file and its snippet
/// layers, so the primary file alone can disagree with the daemon.
pub(crate) fn effective_fcitx5_direct_commit(path: &std::path::Path) -> bool {
    let Ok(loaded) = wayexpand_core::Config::load_read_only(path) else {
        return false;
    };
    let primary = loaded.config.settings.fcitx5_direct_commit;
    let Ok(policy) = policy::load_policy() else {
        return primary;
    };
    let source = loaded.source().to_owned();
    wayexpand_core::FleetConfig::load_standard_with_base_source_and_policy(
        loaded.config,
        &source,
        &policy,
    )
    .map_or(primary, |fleet| fleet.config.settings.fcitx5_direct_commit)
}
