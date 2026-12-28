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

/// The configuration the daemon would serve for `path`: the primary file
/// with its snippet layers, installed packs and administrator policy. The
/// primary file can be valid on its own while the library it belongs to
/// does not load (a pack or organization snippet defining the same
/// trigger), and then the daemon serves nothing from it. The error is a
/// content-free summary.
pub(crate) fn served_config(path: &std::path::Path) -> Result<wayexpand_core::Config, String> {
    wayexpand_core::EffectiveLibrary::load(path)
        .map(|library| library.config)
        .map_err(|error| error.safe_summary())
}

/// Whether `fcitx5_direct_commit` is on in the configuration the daemon
/// serves. Settings are resolved across the primary file and its snippet
/// layers, so the primary file alone can disagree with the daemon. A
/// library that does not load serves nothing, so the setting is off.
pub(crate) fn effective_fcitx5_direct_commit(path: &std::path::Path) -> bool {
    wayexpand_core::EffectiveLibrary::load(path)
        .is_ok_and(|library| library.config.settings.fcitx5_direct_commit)
}
