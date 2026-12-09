//! Administrator-managed organization policy and its enforcement view.

use super::*;

/// Organization-managed policy for compliance and security.
///
/// Root-owned policies enforce constraints on user expansions, preventing
/// accidental or malicious use in sensitive contexts.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct OrganizationPolicy {
    /// Enable strict policy enforcement. When true, any policy violation
    /// is logged as an error and prevents the expansion from executing.
    /// When false, violations are logged as warnings but expansions proceed.
    /// This allows organizations to audit policy behavior before full enforcement.
    pub safe_mode: bool,

    /// Disable command execution entirely. Overrides individual expansion
    /// command settings. Useful for locked-down environments.
    pub disable_commands: bool,

    /// In safe mode, permit only named Action Broker actions and reject
    /// commands that execute a configured program directly. This keeps
    /// reviewed broker actions available while requiring their executable,
    /// environment, and sandbox policy to be administrator-managed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub require_broker_actions: bool,

    /// Disable hotkey execution. Hotkeys still parse but refuse to run.
    pub disable_hotkeys: bool,

    /// Require command-backed expansions and hotkeys to use absolute program
    /// paths. This avoids PATH-dependent command resolution in managed fleets.
    pub require_absolute_commands: bool,

    /// Disable title fallback for app-filtered expansions. When no compositor
    /// app ID is available, matching fails closed instead of using the
    /// user-editable window title. App IDs remain eligible for matching.
    pub disable_title_matching: bool,

    /// Permit weak app-filter operators (`app_id_glob` and `title_contains`)
    /// while safe mode is enabled. Exact app-ID matching remains the default
    /// and is the only form allowed without this explicit override.
    pub allow_weak_app_filters: bool,

    /// Refuse startup unless the selected injector can replace text as one
    /// externally atomic transaction. Enforced only in safe mode, like the
    /// other administrator-owned requirements.
    pub require_atomic_replace: bool,

    /// Refuse startup unless the selected input source can prevent original
    /// physical keys from reaching the application before WayExpand reacts.
    /// This is independent of atomic replacement and is enforced only in
    /// safe mode.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub require_exclusive_capture: bool,

    /// Refuse startup unless the selected injector provides at least this
    /// replacement guarantee: `"best-effort"`, `"verified"` (trigger
    /// confirmed in the target's surrounding text before erasing), or
    /// `"atomic"`. Enforced only in safe mode. `require_atomic_replace = true`
    /// is equivalent to `"atomic"`.
    pub minimum_replacement_guarantee: Option<crate::ReplacementGuarantee>,

    /// Refuse startup unless the selected input source reports sensitive-field
    /// focus (password, PIN, or equivalent).
    pub require_sensitive_focus: bool,

    /// Refuse startup unless the selected input source can observe active
    /// external IME/preedit composition. Local dead-key and Compose tracking
    /// does not satisfy this requirement.
    pub require_composition_aware: bool,

    /// Refuse explicit snippet inserts (`wayexpand insert`, the quick-insert
    /// picker) unless the request names the exact focused window it was
    /// prepared for and that window is still focused. Unverified best-effort
    /// inserts are logged in audit mode and refused in safe mode. Omitted
    /// from saved files when false so older releases can still read them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub require_verified_insert_target: bool,

    /// Disable all state-changing commands on the daemon control socket,
    /// including insert, pause/resume, reload, stop, and usage-stat clearing.
    /// This is enforced in safe mode and is intended for managed deployments
    /// where local applications must not invoke WayExpand on the user's behalf.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disable_control_socket_mutations: bool,

    /// Maximum replacement size in bytes. Replacements larger than this
    /// are rejected. Prevents DoS via huge expansions. 0 = unlimited.
    pub max_replacement_size: usize,

    /// Allowed output backends. If non-empty, only these backends are allowed.
    /// Examples: "libei", "input-method-v2", "ibus", "wlroots", "none"
    pub allowed_backends: Vec<String>,

    /// Allowed curated packs. If non-empty, only these packs are allowed
    /// in ~/.local/share/wayexpand/packs/. Pack names must match directory names.
    pub allowed_packs: Vec<String>,

    /// Accept only packs signed by a trusted signer (safe mode). Applies to
    /// `wayexpand pack import` and to manifest packs in the fleet pack layer.
    pub require_signed_packs: bool,

    /// OpenSSH `allowed_signers` file listing trusted pack signers.
    pub pack_signers_file: String,

    /// Disable the `{{clipboard}}` snippet variable.
    pub disable_clipboard: bool,

    /// Disable the `{{env:NAME}}` snippet variable.
    pub disable_template_env: bool,

    /// Permit secret-dependent templates to use temporary clipboard delivery.
    /// The clipboard protocol does not authenticate its reader, so this is a
    /// deliberate administrator grant and defaults to false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_secret_clipboard_delivery: bool,

    /// Policy violation audit log. When violations occur, they're logged
    /// to journald with this prefix for easy filtering.
    pub audit_prefix: String,
}

impl Default for OrganizationPolicy {
    fn default() -> Self {
        Self {
            safe_mode: false,
            disable_commands: false,
            require_broker_actions: false,
            disable_hotkeys: false,
            require_absolute_commands: false,
            disable_title_matching: false,
            allow_weak_app_filters: false,
            require_atomic_replace: false,
            require_exclusive_capture: false,
            minimum_replacement_guarantee: None,
            require_sensitive_focus: false,
            require_composition_aware: false,
            require_verified_insert_target: false,
            disable_control_socket_mutations: false,
            max_replacement_size: 0,
            allowed_backends: Vec::new(),
            allowed_packs: Vec::new(),
            require_signed_packs: false,
            pack_signers_file: "/etc/wayexpand/pack-signers".to_string(),
            disable_clipboard: false,
            disable_template_env: false,
            allow_secret_clipboard_delivery: false,
            audit_prefix: "wayexpand-policy".to_string(),
        }
    }
}

impl OrganizationPolicy {
    /// Return the policy values that are allowed to block behavior.
    ///
    /// Audit mode deliberately retains the original policy for violation
    /// reporting, but contributes no enforcement values to the engine. This
    /// keeps policy detection and policy enforcement separate at every
    /// backend boundary.
    pub fn effective_enforcement_policy(&self) -> Self {
        if self.safe_mode {
            return self.clone();
        }

        let mut effective = self.clone();
        effective.disable_commands = false;
        effective.require_broker_actions = false;
        effective.disable_hotkeys = false;
        effective.require_absolute_commands = false;
        effective.disable_title_matching = false;
        effective.require_atomic_replace = false;
        effective.require_exclusive_capture = false;
        effective.minimum_replacement_guarantee = None;
        effective.require_sensitive_focus = false;
        effective.require_composition_aware = false;
        effective.require_verified_insert_target = false;
        // This setting is an access-control boundary for daemon RPC, rather
        // than an expansion policy. Honor it even while expansion policies
        // are in audit mode.
        effective.max_replacement_size = 0;
        effective.allowed_backends.clear();
        effective.allowed_packs.clear();
        effective.disable_clipboard = false;
        effective.disable_template_env = false;
        effective.allow_secret_clipboard_delivery = false;
        effective.require_signed_packs = false;
        effective
    }

    /// Check if any policies are active
    /// Whether this policy constrains anything beyond the daemon control
    /// socket. Control-socket fields alone do not make an administrator
    /// policy authoritative over a user's embedded expansion policy.
    pub fn governs_expansion(&self) -> bool {
        Self {
            require_verified_insert_target: false,
            disable_control_socket_mutations: false,
            ..self.clone()
        }
        .is_active()
    }

    /// Resolve the policy a local user-facing feature should apply. An
    /// administrator policy that governs expansions replaces the user's
    /// policy; otherwise only its control-socket restrictions are added.
    /// Keep this merge shared by the GUI and CLI so recovery advice cannot
    /// promise an operation that the picker will refuse.
    pub fn with_administrator_policy(&self, administrator: &Self) -> Self {
        if administrator.governs_expansion() {
            return administrator.effective_enforcement_policy();
        }
        let mut effective = self.clone();
        effective.require_verified_insert_target |= administrator.require_verified_insert_target;
        effective.disable_control_socket_mutations |=
            administrator.disable_control_socket_mutations;
        effective
    }

    pub fn is_active(&self) -> bool {
        self.safe_mode
            || self.disable_commands
            || self.require_broker_actions
            || self.disable_hotkeys
            || self.require_absolute_commands
            || self.disable_title_matching
            || self.allow_weak_app_filters
            || self.require_atomic_replace
            || self.require_exclusive_capture
            || self.minimum_replacement_guarantee.is_some()
            || self.require_sensitive_focus
            || self.require_composition_aware
            || self.require_verified_insert_target
            || self.disable_control_socket_mutations
            || self.max_replacement_size > 0
            || !self.allowed_backends.is_empty()
            || !self.allowed_packs.is_empty()
            || self.disable_clipboard
            || self.disable_template_env
            || self.allow_secret_clipboard_delivery
            || self.require_signed_packs
    }

    /// Check if policy allows a backend
    pub fn backend_allowed(&self, backend: &str) -> bool {
        if self.allowed_backends.is_empty() {
            true
        } else {
            self.allowed_backends.iter().any(|b| b == backend)
        }
    }

    /// Return a human-readable capability violation for a selected deployment.
    pub fn capability_violation(
        &self,
        injector: crate::InjectorCapabilities,
        sensitive_focus: bool,
    ) -> Option<String> {
        self.capability_violation_for_source(
            injector,
            crate::InputSourceCapabilities {
                sensitive_focus,
                ..crate::InputSourceCapabilities::default()
            },
        )
    }

    /// Check guarantees against the explicit capture-source contract.
    pub fn capability_violation_for_source(
        &self,
        injector: crate::InjectorCapabilities,
        source: crate::InputSourceCapabilities,
    ) -> Option<String> {
        if self.require_exclusive_capture && !source.exclusive_capture {
            return Some("selected input source cannot capture keyboard input exclusively".into());
        }
        if self.require_atomic_replace && !injector.has_atomic_replacement_contract() {
            return Some(
                "selected injector cannot guarantee atomic replacement transactions".into(),
            );
        }
        if let Some(minimum) = self.minimum_replacement_guarantee {
            if injector.replacement_guarantee < minimum {
                return Some(format!(
                    "selected injector provides {} replacement; organization policy requires at least {}",
                    injector.replacement_guarantee.as_str(),
                    minimum.as_str()
                ));
            }
        }
        if self.require_sensitive_focus && !source.sensitive_focus {
            return Some(
                "selected input source cannot report password or sensitive-field focus".into(),
            );
        }
        if self.require_composition_aware && !source.composition_aware {
            return Some(
                "selected input source cannot observe active external IME/preedit composition"
                    .into(),
            );
        }
        None
    }

    /// Explain a command-path policy violation. Callers enforce the result in
    /// safe mode and log it while allowing execution in audit mode.
    pub fn command_path_violation(&self, program: &str) -> Option<String> {
        (self.require_absolute_commands && !Path::new(program).is_absolute())
            .then(|| "command program must be an absolute path by organization policy".to_string())
    }

    /// Whether a command-path policy violation should block behavior. Audit
    /// mode reports the same violation but deliberately permits execution.
    pub fn command_path_is_blocked(&self, program: &str) -> bool {
        self.safe_mode && self.command_path_violation(program).is_some()
    }

    /// Check if policy allows a pack
    pub fn pack_allowed(&self, pack_name: &str) -> bool {
        if self.allowed_packs.is_empty() {
            true
        } else {
            self.allowed_packs.iter().any(|p| p == pack_name)
        }
    }

    /// Check if replacement size is allowed
    pub fn replacement_size_allowed(&self, size: usize) -> bool {
        if self.max_replacement_size == 0 {
            true
        } else {
            size <= self.max_replacement_size
        }
    }

    /// Return the complete, content-free explanation for an expansion policy
    /// violation. All input paths use this method so the daemon and IBus do
    /// not drift into different enforcement behavior.
    pub fn expansion_policy_violation(
        &self,
        replacement_size: usize,
        has_command: bool,
        backend: &str,
    ) -> Option<String> {
        let mut violations = Vec::new();
        if has_command && self.disable_commands {
            violations.push("command execution is disabled by organization policy".to_string());
        }
        if !self.replacement_size_allowed(replacement_size) {
            violations.push(format!(
                "replacement size {} bytes exceeds policy limit of {} bytes",
                replacement_size, self.max_replacement_size
            ));
        }
        if !self.backend_allowed(backend) {
            violations.push(format!(
                "backend '{}' is not in allowed list: {:?}",
                backend, self.allowed_backends
            ));
        }
        (!violations.is_empty()).then(|| violations.join("; "))
    }
}
