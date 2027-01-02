//! Unix-only text expansion engine and secure configuration loader.

/// Version of the daemon's stable key/value control-socket status contract.
/// Increment when a consumer must distinguish a newer required field set.
pub const CONTROL_STATUS_SCHEMA: u32 = 49;
/// Stable problem ID in GNOME rollback messages that ask the user to finish
/// restoring input sources by hand; front ends offer to open the keyboard
/// settings when they see it, without parsing the instructions.
pub const GNOME_INPUT_SOURCE_MANUAL_RECOVERY_ID: &str = "WX-GNOME-INPUT-SOURCE-MANUAL-001";

pub use limits::{CommandLimits, COMMAND_LIMITS, CONTROL_MAX_RESPONSE_BYTES};
pub use wayexpand_process_supervisor::containment_mode as command_containment_mode;
pub use wayexpand_process_supervisor::containment_policy_mode as command_containment_policy_mode;

#[cfg(not(unix))]
compile_error!("wayexpand-core currently requires a Unix target");

mod autokey_import;
mod backend;
mod capabilities;
mod clipboard_policy;
mod config;
mod config_identity;
mod daemon_client;
mod daemon_status;
mod desktop_name;
mod effective_library;
mod engine;
mod espanso_hub;
mod executables;
mod expansion_diagnosis;
mod expansion_pause;
mod fleet;
#[cfg(any(test, feature = "fuzzing"))]
#[doc(hidden)]
pub mod fuzzing;
mod grapheme;
mod import_merge;
mod insertion_plan;
mod keys;
pub mod limits;
mod matcher;
mod migration;
mod onboarding;
mod output_text;
#[cfg(test)]
mod ownership_model;
mod pack;
mod paths;
mod policy;
mod profiles;
mod regex_trigger;
mod session_context;
mod setup_resume;
mod store;
mod template;
mod template_dynamic;
mod usage;
mod wayland_seat;

pub use autokey_import::{
    import_autokey, AutoKeyImport, AutoKeyImportError, AutoKeyImportMode, AutoKeyImportReport,
    AutoKeyImportWarning,
};
pub use desktop_name::DesktopName;
pub use import_merge::{
    merge_imported_expansions, merge_imported_expansions_beside_layers, ImportMergeStats,
};

pub use backend::{
    configured_libei_socket, direct_libei_socket_discovered, discover_backends,
    keystroke_max_chars, set_keystroke_max_chars, window_update_channel, BackendKind, BackendState,
    BackendStatus, FocusCheck, FocusStamp, FocusWitness, InjectorCapabilities, InjectorError,
    InjectorErrorKind, InputSource, InputSourceCapabilities, InputSourceError, KeyEventState,
    OutputCheckpoint, OutputProgress, PreflightFailure, PreflightRefusal, ProcessIdentityState,
    ReplacementAdmission, ReplacementDelivery, ReplacementGuarantee, TextInjector,
    WindowIdentitySource, WindowTracker, WindowTrackerError, WindowUpdate, WindowUpdateReceiver,
    WindowUpdateSendError, WindowUpdateSender,
};
pub use capabilities::{all_capabilities, Capabilities, TextMethod};
pub use clipboard_policy::{
    classify_clipboard_content, clipboard_action_allowed, CapabilitySet, ClipboardAction,
    ClipboardContentClass, TemplateCapability, TemplateDependencyMetadata,
};
pub use config::relative_output_path;
pub use config::{
    is_reserved_process_app_id, validate_command_config, AppFilter, ClipboardMode, CommandConfig,
    CommandEnvironment, CompatibilityMode, Config, ConfigError, ConfigMutation, ConfigRevision,
    ExpansionConfig, ExpansionDelivery, FontScale, HotkeyConfig, LoadedConfig, MatchMode,
    OrganizationPolicy, PasteSelection, SettingKey, Settings, TerminalPaste, ValidatedConfig,
    DEFAULT_IBUS_COMMIT_MAX_CHARS, DEFAULT_KEYSTROKE_MAX_CHARS, MAX_IBUS_COMMIT_MAX_CHARS,
    MAX_KEYSTROKE_MAX_CHARS, PROCESS_EXECUTABLE_APP_ID_PREFIX, PROCESS_NAME_APP_ID_PREFIX,
};
pub use config_identity::config_fingerprint;
pub use daemon_client::{
    daemon_socket_path_from, parse_insert_scheduled_id, DaemonClient, DaemonClientError,
    DaemonFocus, DaemonOperation, InsertDelivery, InsertFailure,
};
pub use daemon_status::{DaemonRouteState, DaemonStatus};
pub use effective_library::{
    candidate_regresses, serves_standard_layers, Candidate, EffectiveLibrary, EffectiveLibraryError,
};
pub use engine::route_limit;
pub use engine::{
    command_preview_sandboxed, run_command, run_command_cancellable, run_command_preview,
    BrokerOperation, BrokerProtocolFailure, BrokerUnavailableReason, CheckStatus,
    CommandCacheBudget, CommandError, CommandErrorKind, CommandMetrics, CompletionNotifier,
    ExpansionEngine, ExpansionError, ExpansionResult, ExplainCheck, Explanation, HotkeyError,
    HotkeyResult, InputEvent, InsertError, KeyBinding, KeyResolution, PendingExpansionDispatch,
    PendingExpansionResult, ProcessWaitFailure, ProcessWaitOperation, RouteFit, RouteLimit,
    SensitiveText, TransactionOutcome, TransactionPhase, TransactionReport, WindowContext,
    MAX_WINDOW_INSTANCE_ID_BYTES,
};
pub use engine::{expansion::acts_when_delivered, CaseStyle, ReservationId};
pub use espanso_hub::{
    convert_espanso_hub_package, espanso_hub_pack_id, find_espanso_hub_package, is_espanso_hub,
    is_valid_espanso_hub_name, list_espanso_hub, EspansoHubConversion, EspansoHubError,
    EspansoHubPackage, EspansoHubSummary, ESPANSO_HUB_MANIFEST_FILE, ESPANSO_HUB_PACKAGES_DIR,
    ESPANSO_HUB_PACKAGE_FILE, ESPANSO_HUB_PACK_ID_PREFIX, MAX_HUB_PACKAGE_BYTES,
};
pub use executables::{
    find_wayexpand_executable, in_system_bin_dir, user_installation_bin_dir,
    wayexpand_executable_candidates, SYSTEM_BIN_DIRS,
};
pub use expansion_diagnosis::{
    ExpansionDiagnosis, MatchingBlock, OutcomeKind, RecentOutcome, Verdict, RECENT_OUTCOME_SECS,
};
pub use expansion_pause::{
    expansion_pause_path, expansion_pause_path_for, expansion_paused, expansion_paused_at,
    read_expansion_pause_at, record_expansion_pause, record_expansion_pause_at,
    record_expansion_pause_within, ExpansionPauseReading, ExpansionPauseState,
};
pub use fleet::{
    CandidateLayers, FleetConfig, FleetError, Layer, LibraryLoadMode, MergeStats, Provenance,
};
pub use grapheme::remove_last_grapheme;
pub use insertion_plan::{
    paced_output_duration_ms, paced_replacement_event_count, plan_insertion, plan_replacement,
    InsertionRouteCapabilities, InsertionStrategy,
};
pub use keys::{KeyChord, KeyChordError, Modifiers};
pub use matcher::{EligibleTriggers, Matcher, MatcherBuildError};
pub use migration::{
    import_espanso, import_espanso_with_mode, EspansoImport, EspansoImportMode,
    EspansoImportReport, EspansoImportWarning, EspansoUnsupportedMatch, MigrationError,
};
pub use onboarding::{OnboardingMatcher, OnboardingTriggerResult};
pub use output_text::{validate_output_text, OutputTextError};
pub use pack::{
    import_pack, inspect_pack, is_valid_pack_id, pack_digest, pack_fingerprint, sign_pack,
    trusted_signers_file, verify_pack_signature, PackCompatibility, PackError, PackExpansionReview,
    PackInspection, PackManifest, PackReview, PackRisk, PackVerification, SIGNATURE_FILE,
};
pub use paths::default_config_path;
pub use policy::{
    load_organization_policy, load_organization_policy_from_paths, parse_organization_policy,
    policy_backend_name, pre_flight_check, validate_organization_policy_directory,
    validate_organization_policy_file, MAX_ORGANIZATION_POLICY_BYTES, ORGANIZATION_POLICY_DIR,
    ORGANIZATION_POLICY_PATH,
};
pub use profiles::{
    is_profile_library_file, is_profile_library_path, load_profile_member,
    other_snippet_library_beside, profile_assignments_path, profile_library_path,
    profile_member_identity, profile_name_problem, profile_owner_name, profile_ownership,
    profile_root, read_profile_marker, AssignmentRecovery, InstallationSettings,
    ProfileAssignments, ProfileAssignmentsError, ProfileDirectoryLock, ProfileMarker,
    ProfileOwnership, ProfileSelection, MAX_PROFILE_MARKER_BYTES, PROFILE_MARKER_FILE,
    RESERVED_PROFILE_NAMES,
};
pub use session_context::SessionContextReport;
pub use setup_resume::{
    clear_gnome_ibus_setup_resume, finish_setup_autostart_installed_for,
    gnome_ibus_setup_resume_marker_present, gnome_ibus_setup_resume_pending,
    gnome_ibus_setup_resume_pending_for_session, gnome_ibus_setup_resume_plan,
    gnome_ibus_setup_resume_transaction, gnome_ibus_setup_resume_transaction_pending,
    gnome_setup_plan, gnome_setup_plan_differences, gnome_setup_plan_terminals,
    install_finish_setup_autostart, mark_gnome_ibus_setup_resume,
    mark_gnome_ibus_setup_resume_detailed, remove_finish_setup_autostart_for,
    remove_finish_setup_autostart_for_transaction, setup_build_identity,
    setup_output_paused_for_logout, stable_gui_executable, LoginEntryHeldByOtherSetup,
    SetupResumeError, SetupResumeTransaction, FINISH_SETUP_ARGUMENT,
    FINISH_SETUP_TRANSACTION_OPTION, SETUP_PAUSED_FOR_LOGOUT_LINE,
};
pub use store::{ConfigSnapshot, ConfigStore, ConfigStoreStatus};
pub use template::{
    capture_variables, form_fields, render_template, render_template_preview,
    render_template_with_cursor, template_variables, today_local_date, ClipboardPrefetch,
    ClipboardReader, CompiledTemplate, DateError, FormField, FormFieldKind, FormFieldValidation,
    FormValueError, FormValues, SnippetLibrary, TemplateContext, TemplateError,
};
pub use usage::{
    hotkey_notes, latest_usage_event_sequence, trigger_notes, trigger_risks, usage_stats_path,
    HotkeyNote, SnippetUsage, TriggerRisk, UsageEvent, UsageLine, UsageReport, UsageStats,
};
pub use wayexpand_broker_client::ActionError;
pub use wayland_seat::{select_wayland_seat, WaylandSeatCandidate, WaylandSeatSelectionError};

/// The system temporary directory, or `/tmp` when that path is too long to
/// hold a test's directory name and a Unix socket file name under the
/// kernel's 108-byte `sun_path` limit. For tests that create sockets: with a
/// long `TMPDIR` they failed with "path must be shorter than SUN_LEN".
#[doc(hidden)]
pub fn short_temp_dir() -> std::path::PathBuf {
    let base = std::env::temp_dir();
    if base.as_os_str().len() <= 40 {
        base
    } else {
        std::path::PathBuf::from("/tmp")
    }
}
