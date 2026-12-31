//! Focused-window tracking: window events into the engine and focus snapshots for the control socket.

use crate::*;
use wayexpand_core::{is_profile_library_path, profile_library_path, ProfileSelection};

// The shared core limit leaves room in the 1 KiB control frame for the hex
// token, a u64 generation, and the longest valid UTF-8 trigger (128 scalars).
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// The last published focused window and a counter bumped on every change,
/// so the quick-insert picker can tell focus left and came back.
pub(crate) struct FocusState {
    previous: Option<WindowContext>,
    generation: u64,
    identity_source: wayexpand_core::WindowIdentitySource,
    published_identity_source: wayexpand_core::WindowIdentitySource,
    /// The core focus stamp of the last consumed update. The channel
    /// coalesces updates, so A → B → A can arrive as one update for A;
    /// its stamp has still moved, and that alone invalidates every insert
    /// target issued under the old generation.
    stamp: Option<wayexpand_core::FocusStamp>,
    stamp_moved: bool,
}

impl FocusState {
    /// Start tracking from the window the engine already knows about.
    pub(crate) fn new(previous: Option<WindowContext>) -> Self {
        Self {
            previous,
            generation: 0,
            identity_source: wayexpand_core::WindowIdentitySource::Unavailable,
            published_identity_source: wayexpand_core::WindowIdentitySource::Unavailable,
            stamp: None,
            stamp_moved: false,
        }
    }

    /// Record the focus stamp of a consumed tracker update.
    fn note_update(
        &mut self,
        identity_source: wayexpand_core::WindowIdentitySource,
        stamp: wayexpand_core::FocusStamp,
    ) -> bool {
        let source_changed = self.identity_source != identity_source;
        self.identity_source = identity_source;
        let stamp_changed = self.stamp != Some(stamp);
        if stamp_changed {
            self.stamp = Some(stamp);
            self.stamp_moved = true;
        }
        source_changed || stamp_changed
    }

    /// Advance the generation when the focused window, its identity
    /// source, or the core focus stamp changed since the last publication.
    /// Returns whether a new snapshot must be published.
    fn advance(&mut self, current: Option<&WindowContext>) -> bool {
        let stamp_moved = std::mem::take(&mut self.stamp_moved);
        let same_identity = same_window_identity(self.previous.as_ref(), current);
        if same_identity && self.published_identity_source == self.identity_source && !stamp_moved {
            // Keep the newest title for diagnostics and title-based app
            // filters without treating a retitle as a new insertion target.
            self.previous = current.cloned();
            return false;
        }
        self.previous = current.cloned();
        self.generation = self.generation.wrapping_add(1);
        self.published_identity_source = self.identity_source;
        true
    }
}

/// Titles change during ordinary editing and are useful to app filters, but
/// do not identify a new insertion target. The application and compositor
/// instance identify the target; the focus stamp separately catches a
/// coalesced round trip that returns to this same identity.
fn same_window_identity(previous: Option<&WindowContext>, current: Option<&WindowContext>) -> bool {
    match (previous, current) {
        (None, None) => true,
        (Some(previous), Some(current)) => {
            if previous.app_id != current.app_id {
                return false;
            }
            match (
                previous.instance_id.as_deref().filter(|id| !id.is_empty()),
                current.instance_id.as_deref().filter(|id| !id.is_empty()),
            ) {
                (Some(previous), Some(current)) => previous == current,
                // When a tracker cannot provide a stable instance ID, the
                // title is the only remaining window discriminator. Keep it
                // conservative in that case; with a stable ID, titles are
                // mutable metadata and do not invalidate the target.
                _ => previous.instance_id == current.instance_id && previous.title == current.title,
            }
        }
        _ => false,
    }
}

/// Encode a compositor-issued window identity without hashing it: picker
/// targeting must not collapse distinct IDs through a finite-width hash.
/// Missing, empty, and unreasonably large backend identities are unavailable
/// for exact targeting and therefore make picker insertion clipboard-only.
pub(crate) fn focus_token(window: &WindowContext) -> Option<String> {
    let identity = window.instance_id.as_deref()?.as_bytes();
    if identity.is_empty() || identity.len() > MAX_WINDOW_INSTANCE_ID_BYTES {
        return None;
    }

    let mut token = String::with_capacity(identity.len() * 2);
    for byte in identity {
        token.push(HEX_DIGITS[(byte >> 4) as usize] as char);
        token.push(HEX_DIGITS[(byte & 0x0f) as usize] as char);
    }
    Some(token)
}

/// Whether the focused window may serve as a verified insertion target: it
/// has a token, and the tracker event that reported it confirmed it owns
/// the keyboard. Unknown sources are refused (see
/// [`wayexpand_core::WindowIdentitySource::confirms_keyboard_target`]).
fn exact_target_identity(
    token: Option<&str>,
    source: wayexpand_core::WindowIdentitySource,
) -> bool {
    token.is_some_and(|token| !token.is_empty()) && source.confirms_keyboard_target()
}

pub(crate) fn publish_focus_snapshot(control: &ControlServer, state: &FocusState) {
    control.set_focus_snapshot(focus_snapshot_for(state));
}

fn focus_snapshot_for(state: &FocusState) -> FocusSnapshot {
    let token = state.previous.as_ref().and_then(focus_token);
    let exact_identity = exact_target_identity(token.as_deref(), state.identity_source);
    let diagnostic_app_id = state
        .previous
        .as_ref()
        .and_then(|window| window.app_id.as_deref())
        .and_then(sanitize_diagnostic_app_id);
    FocusSnapshot {
        generation: state.generation,
        exact_window_identity: exact_identity,
        token,
        diagnostic_app_id,
    }
}

/// App IDs are exposed only through an explicit, local diagnostic command.
/// Keep the response single-line and bounded, and reject non-identifier data.
fn sanitize_diagnostic_app_id(app_id: &str) -> Option<String> {
    if let Some(path) = app_id.strip_prefix(wayexpand_core::PROCESS_EXECUTABLE_APP_ID_PREFIX) {
        let executable = std::path::Path::new(path);
        if path.is_empty()
            || path.chars().count() > wayexpand_core::limits::MAX_PROCESS_EXECUTABLE_PATH_CHARS
            || !executable.is_absolute()
            || path.chars().any(char::is_control)
            || executable.components().any(|component| {
                matches!(
                    component,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            })
            || path.split('/').skip(1).any(str::is_empty)
        {
            return None;
        }
        return Some(app_id.to_owned());
    }
    if app_id.is_empty()
        || app_id.len() > 128
        || !app_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return None;
    }
    Some(app_id.to_ascii_lowercase())
}

impl Daemon {
    /// Route exact application IDs to private local profiles. A transition
    /// pauses matching until the requested library has loaded successfully.
    /// While assignments exist and the focused application is unknown,
    /// matching stays paused: an assigned application must never be served
    /// the primary library (WX-1229-02).
    pub(crate) fn update_profile_for_focus(&mut self) -> Result<()> {
        let app_id = self
            .config
            .engine
            .current_window()
            .and_then(|window| window.app_id.as_deref());
        let selection = if self.profile_assignments_unavailable {
            // No valid assignments yet: as for an unknown application,
            // pause rather than guess which library this one gets.
            ProfileSelection::UnknownApplication
        } else {
            self.profile_assignments.select(app_id)
        };
        let profile = match selection {
            ProfileSelection::UnknownApplication => {
                if !self.profile_switch_pending {
                    process_event(
                        &mut self.config.engine,
                        InputEvent::PauseChanged(true),
                        None,
                        &self.policy,
                        self.active_backend,
                    )?;
                    self.profile_switch_pending = true;
                }
                return Ok(());
            }
            ProfileSelection::Base => None,
            ProfileSelection::Assigned(name) => Some(name),
        };
        // Runs on every input event: compare without building a path, and
        // allocate the target only when a switch is actually needed.
        if !is_profile_library_path(self.config.path(), &self.path, profile) {
            let target = profile_library_path(&self.path, profile);
            if !self.profile_switch_pending {
                process_event(
                    &mut self.config.engine,
                    InputEvent::PauseChanged(true),
                    None,
                    &self.policy,
                    self.active_backend,
                )?;
                self.profile_switch_pending = true;
            }
            self.config.switch_path(target);
        } else if self.profile_switch_pending && self.config.healthy() {
            process_event(
                &mut self.config.engine,
                InputEvent::PauseChanged(self.paused),
                None,
                &self.policy,
                self.active_backend,
            )?;
            self.profile_switch_pending = false;
        }
        Ok(())
    }

    pub(crate) fn reload_profile_assignments(&mut self) {
        let loaded = match wayexpand_core::ProfileAssignments::load_for_primary(&self.path) {
            // Another library's profiles (WX-1231G-01): none for this one.
            Err(wayexpand_core::ProfileAssignmentsError::ForeignOwner { .. }) => {
                Ok(wayexpand_core::ProfileAssignments::default())
            }
            other => other,
        };
        match loaded {
            Ok(assignments) => {
                self.profile_assignments = assignments;
                if self.profile_assignments_unavailable {
                    info!("application profile assignments repaired; matching resumes");
                }
                self.profile_assignments_unavailable = false;
                crate::status::set_profile_assignments_unavailable(false);
            }
            Err(error) => {
                let error = error.safe_summary();
                if self.profile_assignments_unavailable {
                    warn!(%error, "application profile assignments still cannot be read; matching stays paused")
                } else {
                    warn!(%error, "application profile assignments rejected; keeping the last valid assignments")
                }
            }
        }
    }
}

/// Drain any pending window-change events from the tracker's receiver
/// and apply them to the engine. This prevents app-filter races where a
/// focus change arrives between input-event wait and processing.
pub(crate) fn drain_pending_window_events(
    window_tracker: &Option<backend_lifecycle::WindowTrackerHandle>,
    engine: &mut ExpansionEngine,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
    control: &ControlServer,
    focus_state: &mut FocusState,
) -> Result<()> {
    let receiver = window_tracker.as_ref().map(|tracker| &tracker.receiver);
    if let Some(update) = backend_lifecycle::drain_pending_window_events(receiver) {
        let window_opt = update.window;
        let stamp = update.stamp;
        // The identity source comes from the same update as the window, so
        // it always describes this event. A weak activated-toplevel
        // identifier can invalidate output without authorizing a verified
        // keyboard insertion target.
        let focus_transition = focus_state.note_update(update.identity_source, stamp);
        crate::status::record_window_tracker_update(window_opt.as_ref());
        // Process the new identity before moving the output guard's baseline.
        // While this event is being applied, any in-flight output still
        // compares its immutable transaction stamp with the tracker's live
        // identity and therefore stops on a focus change.
        apply_focus_change_before_advancing_guard(
            &crate::assurance::GuardState::global(),
            stamp,
            || {
                apply_focus_update_to_engine(
                    engine,
                    window_opt,
                    focus_transition,
                    policy,
                    active_backend,
                )
            },
        )?;
    }
    // Output for the new window must use that window's paste mode.
    crate::paste::update_focused_mode(engine);
    // Runs on every loop iteration: compare by reference and publish only on
    // an actual focus change.
    if focus_state.advance(engine.current_window()) {
        publish_focus_snapshot(control, focus_state);
    }
    let focus_known = window_tracker
        .as_ref()
        .is_some_and(backend_lifecycle::WindowTrackerHandle::is_connected)
        && engine
            .current_window()
            .and_then(|window| window.app_id.as_deref())
            .is_some();
    crate::status::set_capture_app_scope_state(
        engine.terminal_apps_only(),
        focus_known,
        !engine.terminal_apps_only() || engine.focused_app_is_terminal(),
    );
    Ok(())
}

/// Apply a coalesced tracker snapshot without allowing matcher state from an
/// earlier focus generation to survive merely because the final identity is
/// unchanged (for example, A → B → A between reactor iterations).
fn apply_focus_update_to_engine(
    engine: &mut ExpansionEngine,
    window: Option<WindowContext>,
    focus_transition: bool,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
) -> std::result::Result<(), Box<EventError>> {
    if focus_transition {
        process_event(engine, InputEvent::Reset, None, policy, active_backend)?;
    }
    process_event(
        engine,
        InputEvent::WindowChanged(window),
        None,
        policy,
        active_backend,
    )
}

/// Keep output checkpoints invalidated until the input engine has applied the
/// same focus snapshot. Advancing the shared guard first can make an in-flight
/// transaction compare against its new target and continue into that window.
fn apply_focus_change_before_advancing_guard(
    guard: &crate::assurance::GuardState,
    stamp: wayexpand_core::FocusStamp,
    apply: impl FnOnce() -> std::result::Result<(), Box<EventError>>,
) -> std::result::Result<(), Box<EventError>> {
    let result = apply();
    // Advance even when applying failed: the engine has already seen the new
    // window, and a guard left on the old stamp would refuse every later
    // output as "focused window changed" until the next focus change.
    guard.set_stamp(stamp);
    result
}

#[cfg(test)]
mod tests {

    #[test]
    fn coalesced_focus_round_trips_still_advance_the_insert_generation() {
        use wayexpand_core::WindowIdentitySource::{ResourceClass, ToplevelMayNotOwnKeyboardFocus};
        let window = |id: &str| {
            Some(WindowContext {
                app_id: Some("editor".into()),
                title: None,
                instance_id: Some(id.into()),
            })
        };
        let (sender, receiver) = wayexpand_core::window_update_channel();
        let mut state = super::FocusState::new(None);
        let consume = |state: &mut super::FocusState| {
            let update = receiver.try_recv_update().unwrap();
            state.note_update(update.identity_source, update.stamp);
            state.advance(update.window.as_ref())
        };
        sender
            .send_with_identity(window("a"), ResourceClass)
            .unwrap();
        assert!(consume(&mut state));
        let issued = state.generation;

        // A → B → A before the daemon drains: one coalesced update for A.
        sender
            .send_with_identity(window("b"), ResourceClass)
            .unwrap();
        sender
            .send_with_identity(window("a"), ResourceClass)
            .unwrap();
        assert!(
            consume(&mut state),
            "the round trip must not keep the old generation"
        );
        assert_ne!(state.generation, issued);
        let issued = state.generation;

        // Confirmed → unconfirmed → confirmed for the same window.
        sender
            .send_with_identity(window("a"), ToplevelMayNotOwnKeyboardFocus)
            .unwrap();
        sender
            .send_with_identity(window("a"), ResourceClass)
            .unwrap();
        assert!(consume(&mut state));
        assert_ne!(state.generation, issued);
        let issued = state.generation;

        // A title-only update moves nothing.
        sender
            .send_with_identity(
                Some(WindowContext {
                    title: Some("draft *".into()),
                    ..window("a").unwrap()
                }),
                ResourceClass,
            )
            .unwrap();
        let update = receiver.try_recv_update().unwrap();
        state.note_update(update.identity_source, update.stamp);
        assert!(!state.advance(update.window.as_ref()));
        assert_eq!(state.generation, issued);
        assert_eq!(
            state
                .previous
                .as_ref()
                .and_then(|window| window.title.as_deref()),
            Some("draft *")
        );
    }

    #[test]
    fn coalesced_focus_round_trip_clears_the_real_engine_match_buffer() {
        use std::sync::Arc;
        use wayexpand_core::{Config, ExpansionEngine, InputEvent};

        let config = Config::parse(
            r#"[[expansion]]
trigger = ";ab"
replacement = "expanded"

[[expansion]]
trigger = ";cmd"
replacement = "command result"
command = { program = "/usr/bin/true" }
"#,
        )
        .unwrap();
        let mut engine =
            ExpansionEngine::from_validated(Arc::new(config.validate_snapshot().unwrap()));
        let (sender, receiver) = wayexpand_core::window_update_channel();
        let mut focus = super::FocusState::new(None);
        let policy = wayexpand_core::OrganizationPolicy::default();
        let apply_latest = |focus: &mut super::FocusState, engine: &mut ExpansionEngine| {
            let update = receiver.try_recv_update().unwrap();
            let transition = focus.note_update(update.identity_source, update.stamp);
            super::apply_focus_update_to_engine(engine, update.window, transition, &policy, "test")
                .unwrap();
        };

        sender
            .send_with_identity(window("a"), WindowIdentitySource::ResourceClass)
            .unwrap();
        apply_latest(&mut focus, &mut engine);
        assert!(engine.process(InputEvent::Text(";a".into())).is_empty());

        // The receiver sees only A, but the channel's stamp records the
        // intervening B focus and return to A.
        sender
            .send_with_identity(window("b"), WindowIdentitySource::ResourceClass)
            .unwrap();
        sender
            .send_with_identity(window("a"), WindowIdentitySource::ResourceClass)
            .unwrap();
        apply_latest(&mut focus, &mut engine);

        assert!(
            engine.process(InputEvent::Text("b".into())).is_empty(),
            "a trigger prefix typed before the focus round trip must not complete afterward"
        );

        let mut pending = engine.process_deferred(InputEvent::Text(";cmd".into()));
        assert_eq!(pending.len(), 1);
        sender
            .send_with_identity(window("b"), WindowIdentitySource::ResourceClass)
            .unwrap();
        sender
            .send_with_identity(window("a"), WindowIdentitySource::ResourceClass)
            .unwrap();
        apply_latest(&mut focus, &mut engine);
        assert!(matches!(
            engine.dispatch_pending_with_policy(pending.remove(0), 0),
            Err(wayexpand_core::CommandError::StaleInput)
        ));
    }
    use super::{
        apply_focus_change_before_advancing_guard, exact_target_identity, focus_token,
        sanitize_diagnostic_app_id,
    };
    use std::path::Path;
    use wayexpand_core::{
        is_profile_library_path as is_profile_path, profile_library_path as profile_path,
    };
    use wayexpand_core::{window_update_channel, FocusCheck, WindowContext, WindowIdentitySource};

    #[test]
    fn focus_guard_remains_invalidated_until_engine_applies_the_new_window() {
        let guard = crate::assurance::GuardState::default();
        let (sender, receiver) = window_update_channel();
        guard.set_witness(Some(receiver.focus_witness()));
        sender
            .send_with_identity(
                window("window-a"),
                wayexpand_core::WindowIdentitySource::ResourceClass,
            )
            .unwrap();
        let (_, original_stamp) = receiver.try_recv_stamped().unwrap();
        guard.set_stamp(original_stamp);

        sender
            .send_with_identity(
                window("window-b"),
                wayexpand_core::WindowIdentitySource::ResourceClass,
            )
            .unwrap();
        let (_, new_stamp) = receiver.try_recv_stamped().unwrap();
        assert_eq!(guard.focus(), FocusCheck::Changed);

        apply_focus_change_before_advancing_guard(&guard, new_stamp, || {
            assert_eq!(
                guard.focus(),
                FocusCheck::Changed,
                "an output in flight must remain tied to the prior target during engine update"
            );
            Ok(())
        })
        .unwrap();

        assert_eq!(guard.focus(), FocusCheck::Unchanged);
    }

    fn window(instance: &str) -> Option<WindowContext> {
        Some(WindowContext {
            app_id: Some("org.example.Editor".into()),
            title: Some("document".into()),
            instance_id: Some(instance.into()),
        })
    }

    #[test]
    fn diagnostic_app_id_is_bounded_and_single_line() {
        assert_eq!(
            sanitize_diagnostic_app_id("Org.KDE.Konsole").as_deref(),
            Some("org.kde.konsole")
        );
        assert_eq!(sanitize_diagnostic_app_id("bad\nid"), None);
        assert_eq!(sanitize_diagnostic_app_id(&"x".repeat(129)), None);
    }

    #[test]
    fn explicit_focus_diagnostic_accepts_only_sanitized_process_executable_identity() {
        let prefix = wayexpand_core::PROCESS_EXECUTABLE_APP_ID_PREFIX;
        assert_eq!(
            sanitize_diagnostic_app_id(&format!("{prefix}/usr/bin/konsole")).as_deref(),
            Some("process-executable:/usr/bin/konsole")
        );
        assert_eq!(
            sanitize_diagnostic_app_id(&format!("{prefix}relative/konsole")),
            None
        );
        assert_eq!(
            sanitize_diagnostic_app_id(&format!("{prefix}//usr/bin/konsole")),
            None
        );
        assert_eq!(
            sanitize_diagnostic_app_id(&format!("{prefix}/usr/bin/../bin/konsole")),
            None
        );
        assert_eq!(
            sanitize_diagnostic_app_id(&format!("{prefix}/usr/bin/konsole\ninjected")),
            None
        );
    }

    #[test]
    fn profile_path_comparison_matches_the_built_target() {
        let base = Path::new("/home/user/.config/wayexpand/expansions.toml");
        for profile in [None, Some("work"), Some("work.v2"), Some("personal")] {
            let target = profile_path(base, profile);
            assert!(is_profile_path(&target, base, profile), "{profile:?}");
        }
        let work = profile_path(base, Some("work"));
        assert!(!is_profile_path(&work, base, None));
        assert!(!is_profile_path(base, base, Some("work")));
        assert!(!is_profile_path(&work, base, Some("personal")));
        assert!(!is_profile_path(
            Path::new("/home/user/.config/wayexpand/other/work.toml"),
            base,
            Some("work")
        ));
        assert!(!is_profile_path(
            Path::new("/elsewhere/profiles/work.toml"),
            base,
            Some("work")
        ));
        assert!(!is_profile_path(
            Path::new("/home/user/.config/wayexpand/profiles/work.json"),
            base,
            Some("work")
        ));

        let relative = Path::new("expansions.toml");
        let target = profile_path(relative, Some("work"));
        assert_eq!(target, Path::new("profiles/work.toml"));
        assert!(is_profile_path(&target, relative, Some("work")));
    }

    #[test]
    fn exact_window_tokens_differ_for_same_app_and_title() {
        let first = WindowContext {
            app_id: Some("org.kde.konsole".into()),
            title: Some("bash".into()),
            instance_id: Some("window-a".into()),
        };
        let second = WindowContext {
            instance_id: Some("window-b".into()),
            ..first.clone()
        };
        let first_token = focus_token(&first).unwrap();
        let second_token = focus_token(&second).unwrap();
        assert_ne!(first_token, second_token);
        assert_eq!(first_token, "77696e646f772d61");
    }

    #[test]
    fn empty_missing_and_oversized_window_ids_are_not_exact_identity() {
        let missing = WindowContext {
            app_id: Some("org.example.Editor".into()),
            title: Some("Document".into()),
            instance_id: None,
        };
        let empty = WindowContext {
            instance_id: Some(String::new()),
            ..missing.clone()
        };
        let oversized = WindowContext {
            instance_id: Some("x".repeat(super::MAX_WINDOW_INSTANCE_ID_BYTES + 1)),
            ..missing
        };

        assert_eq!(focus_token(&empty), None);
        assert_eq!(focus_token(&oversized), None);
        assert_eq!(
            focus_token(&WindowContext {
                instance_id: None,
                ..empty
            }),
            None
        );
    }

    #[test]
    fn exact_window_encoding_is_injective_for_distinct_ids() {
        let first = WindowContext {
            instance_id: Some("window-α".into()),
            app_id: None,
            title: None,
        };
        let second = WindowContext {
            instance_id: Some("window-β".into()),
            ..first.clone()
        };
        assert_ne!(focus_token(&first), focus_token(&second));
    }

    #[test]
    fn the_published_snapshot_uses_the_identity_source_of_its_event() {
        let window = WindowContext {
            app_id: Some("kitty".into()),
            title: None,
            instance_id: Some("window-7".into()),
        };
        let mut state = super::FocusState::new(Some(window));
        // A fresh state claims nothing until an update says otherwise.
        assert!(!super::focus_snapshot_for(&state).exact_window_identity);
        state.identity_source = WindowIdentitySource::DesktopFileName;
        assert!(super::focus_snapshot_for(&state).exact_window_identity);
        state.identity_source = WindowIdentitySource::LayerMayOwnKeyboardFocus;
        let snapshot = super::focus_snapshot_for(&state);
        assert!(!snapshot.exact_window_identity);
        assert!(snapshot.token.is_some(), "focus changes stay detectable");
    }

    #[test]
    fn activated_toplevel_token_invalidates_focus_but_is_not_a_verified_target() {
        let window = WindowContext {
            app_id: None,
            title: None,
            instance_id: Some("cosmic-toplevel-42".into()),
        };
        let token = focus_token(&window).expect("toplevel identity still tracks changes");

        assert!(!exact_target_identity(
            Some(&token),
            WindowIdentitySource::ToplevelMayNotOwnKeyboardFocus,
        ));
        assert!(!exact_target_identity(
            Some(&token),
            WindowIdentitySource::LayerMayOwnKeyboardFocus,
        ));
        assert!(exact_target_identity(
            Some(&token),
            WindowIdentitySource::ResourceClass,
        ));
    }
}
