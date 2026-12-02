//! Organization policy and runtime capability reporting.

use crate::*;

pub(crate) fn load_policy() -> Result<OrganizationPolicy> {
    wayexpand_core::load_organization_policy().map_err(|error| anyhow::anyhow!(error))
}

pub(crate) fn absolute_command_policy_diagnostic(
    policy: &OrganizationPolicy,
) -> Option<&'static str> {
    policy
        .require_absolute_commands
        .then_some(if policy.safe_mode {
            "Require absolute command paths: enforced"
        } else {
            "Require absolute command paths: audit only"
        })
}

pub(crate) fn exclusive_capture_policy_diagnostic(
    policy: &OrganizationPolicy,
) -> Option<&'static str> {
    policy
        .require_exclusive_capture
        .then_some(if policy.safe_mode {
            "Require exclusive keyboard capture: enforced"
        } else {
            "Require exclusive keyboard capture: audit only"
        })
}

pub(crate) fn composition_policy_diagnostic(policy: &OrganizationPolicy) -> Option<&'static str> {
    policy
        .require_composition_aware
        .then_some(if policy.safe_mode {
            "Require external IME/preedit awareness: enforced"
        } else {
            "Require external IME/preedit awareness: audit only"
        })
}

pub(crate) fn print_policy_diagnostics_json(
    policy_result: &Result<OrganizationPolicy>,
) -> serde_json::Value {
    let policy_json = match policy_result {
        Ok(policy) => {
            serde_json::json!({
                "valid": true,
                "safe_mode": policy.safe_mode,
                "disable_commands": policy.disable_commands,
                "require_broker_actions": policy.require_broker_actions,
                "require_absolute_commands": policy.require_absolute_commands,
                "require_atomic_replace": policy.require_atomic_replace,
                "require_exclusive_capture": policy.require_exclusive_capture,
                "minimum_replacement_guarantee": policy
                    .minimum_replacement_guarantee
                    .map(wayexpand_core::ReplacementGuarantee::as_str),
                "require_sensitive_focus": policy.require_sensitive_focus,
                "require_composition_aware": policy.require_composition_aware,
                "require_verified_insert_target": policy.require_verified_insert_target,
                "allow_secret_clipboard_delivery": policy.allow_secret_clipboard_delivery,
                "disable_control_socket_mutations": policy.disable_control_socket_mutations,
                "disable_hotkeys": policy.disable_hotkeys,
                "disable_title_matching": policy.disable_title_matching,
                "max_replacement_size": policy.max_replacement_size,
                "allowed_backends": policy.allowed_backends,
                "allowed_packs": policy.allowed_packs,
                "audit_prefix": policy.audit_prefix,
                "is_active": policy.is_active(),
                "effective": effective_policy_report(policy),
            })
        }
        Err(error) => {
            serde_json::json!({
                "valid": false,
                "error": error.to_string(),
            })
        }
    };

    serde_json::json!({
        "path": wayexpand_core::ORGANIZATION_POLICY_PATH,
        "exists": Path::new(wayexpand_core::ORGANIZATION_POLICY_PATH).exists(),
        "policy": policy_json,
    })
}

/// Machine-readable policy view for CI and fleet controllers. It deliberately
/// shows both the configured value and the value consumed by enforcement.
pub(crate) fn effective_policy_report(policy: &OrganizationPolicy) -> serde_json::Value {
    let configured = serde_json::to_value(policy).unwrap_or(serde_json::Value::Null);
    let effective = serde_json::to_value(policy.effective_enforcement_policy())
        .unwrap_or(serde_json::Value::Null);
    let mut controls = serde_json::Map::new();
    let mut audit_only = Vec::new();
    let mut unsupported = Vec::new();

    if let (Some(configured_fields), Some(effective_fields)) =
        (configured.as_object(), effective.as_object())
    {
        let mut all_fields = configured_fields.clone();
        for name in [
            "require_broker_actions",
            "require_exclusive_capture",
            "require_verified_insert_target",
            "allow_secret_clipboard_delivery",
            "disable_control_socket_mutations",
        ] {
            all_fields
                .entry(name)
                .or_insert(serde_json::Value::Bool(false));
        }
        for (name, configured_value) in &all_fields {
            if matches!(
                name.as_str(),
                "safe_mode" | "pack_signers_file" | "audit_prefix"
            ) {
                continue;
            }
            let effective_value = effective_fields
                .get(name)
                .cloned()
                .unwrap_or(serde_json::Value::Bool(false));
            let configured_on = match configured_value {
                serde_json::Value::Bool(value) => *value,
                serde_json::Value::Number(value) => value.as_u64().unwrap_or(1) != 0,
                serde_json::Value::String(value) => !value.is_empty(),
                serde_json::Value::Array(values) => !values.is_empty(),
                serde_json::Value::Null => false,
                serde_json::Value::Object(_) => true,
            };
            let status = if !configured_on {
                "not_configured"
            } else if name == "allow_secret_clipboard_delivery"
                && effective_value.as_bool() == Some(true)
            {
                "explicit_grant"
            } else if name == "disable_control_socket_mutations" || policy.safe_mode {
                "enforced"
            } else if configured_value == &effective_value {
                "configured_non_enforcing"
            } else {
                "audit_only"
            };
            if status == "audit_only" {
                audit_only.push(name.clone());
            }
            if name == "require_composition_aware" && configured_on {
                // The current desktop input-source contracts do not expose
                // external IME/preedit state; this requirement cannot be met.
                unsupported.push(name.clone());
            }
            let support = if !configured_on {
                "not_required"
            } else if name == "require_composition_aware" {
                "unsupported"
            } else if matches!(
                name.as_str(),
                "require_atomic_replace"
                    | "require_exclusive_capture"
                    | "minimum_replacement_guarantee"
                    | "require_sensitive_focus"
            ) {
                "session_dependent"
            } else {
                "supported"
            };
            controls.insert(
                name.clone(),
                serde_json::json!({
                    "configured": configured_value,
                    "effective": effective_value,
                    "status": status,
                    "support": support,
                }),
            );
        }
    }

    serde_json::json!({
        "mode": if policy.safe_mode { "enforcement" } else { "audit_only" },
        "safe_mode": policy.safe_mode,
        "controls": controls,
        "audit_only_controls": audit_only,
        "unsupported_controls": unsupported,
        "capability_assessment": "session_dependent; inspect doctor session_capabilities and route readiness",
    })
}

pub(crate) fn print_capabilities_diagnostics() {
    println!("\nBackend capabilities:");
    let all_caps = all_capabilities();
    for caps in all_caps {
        let env_support = if caps.environment_compatible() {
            "yes"
        } else {
            "no"
        };
        println!(
            "  {}: environment compatible: {}",
            caps.backend_name, env_support
        );
        println!("      live protocol probe: reported separately above (not inferred here)");
        println!("    Features: {}", caps.feature_summary);
        for limitation in caps.limitations {
            println!("    Limitation: {limitation}");
        }
        println!(
            "    Max replacement: {}",
            if caps.max_replacement_size == 0 {
                "unlimited".to_string()
            } else {
                format!("{} bytes", caps.max_replacement_size)
            }
        );
    }
}

pub(crate) fn print_capabilities_diagnostics_json() -> serde_json::Value {
    let all_caps = all_capabilities();
    let caps_json: Vec<_> = all_caps
        .iter()
        .map(|caps| {
            serde_json::json!({
                "backend": caps.backend_name,
                "environment_compatible": caps.environment_compatible(),
                "multiline": caps.multiline,
                "exclusive_capture": caps.exclusive_capture,
                "text_method": caps.text_method.to_string(),
                "max_replacement_size": caps.max_replacement_size,
                "feature_summary": caps.feature_summary,
                "limitations": caps.limitations,
            })
        })
        .collect();
    serde_json::Value::Array(caps_json)
}

pub(crate) fn print_policy_diagnostics() -> bool {
    if !Path::new(wayexpand_core::ORGANIZATION_POLICY_PATH).exists() {
        println!(
            "Organization policy: {} (not found, using default permissive policy)",
            wayexpand_core::ORGANIZATION_POLICY_PATH
        );
        return true;
    }

    match load_policy() {
        Ok(policy) => {
            println!(
                "Organization policy: {} (valid)",
                wayexpand_core::ORGANIZATION_POLICY_PATH
            );
            println!(
                "  Enforcement mode: {}",
                if policy.safe_mode {
                    "ENFORCEMENT (safe_mode=true)"
                } else {
                    "AUDIT ONLY (safe_mode=false; expansion restrictions do not block)"
                }
            );
            if !policy.safe_mode && policy.disable_control_socket_mutations {
                println!(
                    "  Control-socket mutation restriction: enforced independently of audit mode"
                );
            }
            if policy.is_active() {
                println!(
                    "  Safe mode: {}",
                    if policy.safe_mode {
                        "enabled"
                    } else {
                        "disabled"
                    }
                );
                if policy.disable_commands {
                    println!("  Disable commands: enabled");
                }
                if policy.require_broker_actions {
                    println!(
                        "  Require broker actions: {}",
                        if policy.safe_mode {
                            "enforced"
                        } else {
                            "audit only"
                        }
                    );
                }
                if let Some(diagnostic) = absolute_command_policy_diagnostic(&policy) {
                    println!("  {diagnostic}");
                }
                if let Some(diagnostic) = exclusive_capture_policy_diagnostic(&policy) {
                    println!("  {diagnostic}");
                }
                if let Some(diagnostic) = composition_policy_diagnostic(&policy) {
                    println!("  {diagnostic}");
                }
                if policy.disable_hotkeys {
                    println!("  Disable hotkeys: enabled");
                }
                if policy.disable_title_matching {
                    println!("  Disable title matching: enabled");
                }
                if policy.max_replacement_size > 0 {
                    println!(
                        "  Max replacement size: {} bytes",
                        policy.max_replacement_size
                    );
                }
                if !policy.allowed_backends.is_empty() {
                    println!("  Allowed backends: {:?}", policy.allowed_backends);
                }
                if !policy.allowed_packs.is_empty() {
                    println!("  Allowed packs: {:?}", policy.allowed_packs);
                }
                if !policy.audit_prefix.is_empty() {
                    println!("  Audit prefix: {}", policy.audit_prefix);
                }
            } else {
                println!("  (all constraints disabled, using defaults)");
            }
            true
        }
        Err(error) => {
            println!(
                "Organization policy: {} (invalid: {})",
                wayexpand_core::ORGANIZATION_POLICY_PATH,
                error
            );
            false
        }
    }
}
