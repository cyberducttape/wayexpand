//! Stable wire types shared by the WayExpand daemon and Action Broker.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};

pub const MAX_OUTPUT_BYTES: usize = 128 * 1024;
pub const MAX_ACTION_ID_BYTES: usize = 256;
pub const MAX_ACTION_PARAMETERS: usize = 16;
pub const MAX_ACTION_PARAMETER_BYTES: usize = 4096;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActionRequest {
    pub action_id: String,
    pub timeout_ms: u64,
    pub inherit_env: bool,
    pub env_vars: Vec<String>,
    pub stdout_capture: bool,
    /// User-supplied values validated against the broker's action schema.
    /// Older clients omit this field and remain compatible with actions that
    /// do not declare parameters.
    #[serde(default)]
    pub parameters: BTreeMap<String, String>,
}

impl std::fmt::Debug for ActionRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ActionRequest")
            .field("action_id", &self.action_id)
            .field("timeout_ms", &self.timeout_ms)
            .field("inherit_env", &self.inherit_env)
            .field("forwarded_environment_count", &self.env_vars.len())
            .field("stdout_capture", &self.stdout_capture)
            .field("parameter_count", &self.parameters.len())
            .finish()
    }
}

impl Drop for ActionRequest {
    fn drop(&mut self) {
        use zeroize::Zeroize;

        for value in &mut self.env_vars {
            value.zeroize();
        }
        for value in self.parameters.values_mut() {
            value.zeroize();
        }
    }
}

impl ActionRequest {
    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_requests_without_parameters_remain_wire_compatible() {
        let request: ActionRequest = serde_json::from_str(
            r#"{"action_id":"report","timeout_ms":1000,"inherit_env":false,"env_vars":[],"stdout_capture":true}"#,
        )
        .unwrap();
        assert!(request.parameters.is_empty());
    }

    #[test]
    fn parameterized_requests_round_trip_as_plain_data() {
        let request = ActionRequest {
            action_id: "list-pods".into(),
            timeout_ms: 1000,
            inherit_env: false,
            env_vars: vec![],
            stdout_capture: true,
            parameters: [("namespace".into(), "prod; $(echo data)".into())]
                .into_iter()
                .collect(),
        };
        let encoded = serde_json::to_vec(&request).unwrap();
        let decoded: ActionRequest = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.parameters, request.parameters);
    }

    #[test]
    fn action_request_debug_redacts_forwarded_values_and_parameters() {
        let request = ActionRequest {
            action_id: "report".into(),
            timeout_ms: 1000,
            inherit_env: false,
            env_vars: vec!["TOKEN=synthetic-environment-secret".into()],
            stdout_capture: true,
            parameters: [("token".into(), "synthetic-parameter-secret".into())]
                .into_iter()
                .collect(),
        };

        let debug = format!("{request:?}");

        assert!(!debug.contains("synthetic-environment-secret"));
        assert!(!debug.contains("synthetic-parameter-secret"));
        assert!(debug.contains("forwarded_environment_count: 1"));
        assert!(debug.contains("parameter_count: 1"));
    }

    #[test]
    fn action_responses_debug_redacts_child_output_and_error_details() {
        let success = ActionResponse::Success(ActionOutput {
            exit_code: 0,
            stdout: "synthetic-child-output-secret".into(),
            stderr: "synthetic-child-stderr-secret".into(),
            stdout_truncated: false,
            stderr_truncated: false,
            duration_ms: 10,
        });
        let failure = ActionResponse::Error(ActionError::ExitFailure {
            action_id: "report".into(),
            exit_code: 1,
            stderr: "synthetic-error-stderr-secret".into(),
        });

        let debug = format!("{success:?} {failure:?}");

        for secret in [
            "synthetic-child-output-secret",
            "synthetic-child-stderr-secret",
            "synthetic-error-stderr-secret",
        ] {
            assert!(
                !debug.contains(secret),
                "action response debug output must redact child output"
            );
        }
        assert!(debug.contains("stdout_bytes"));
        assert!(debug.contains("stderr_bytes"));
    }

    #[test]
    fn action_output_zeroizes_captured_streams() {
        let mut output = ActionOutput {
            exit_code: 0,
            stdout: "synthetic captured stdout".into(),
            stderr: "synthetic captured stderr".into(),
            stdout_truncated: false,
            stderr_truncated: false,
            duration_ms: 10,
        };
        let stdout = (output.stdout.as_ptr(), output.stdout.len());
        let stderr = (output.stderr.as_ptr(), output.stderr.len());

        output.zeroize_output();

        for (pointer, length) in [stdout, stderr] {
            // The zeroized String keeps its allocation until `output` drops.
            let residual = unsafe { std::slice::from_raw_parts(pointer, length) };
            assert!(residual.iter().all(|byte| *byte == 0));
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ActionOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    #[serde(default)]
    pub stdout_truncated: bool,
    #[serde(default)]
    pub stderr_truncated: bool,
    pub duration_ms: u64,
}

impl std::fmt::Debug for ActionOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ActionOutput")
            .field("exit_code", &self.exit_code)
            .field("stdout_bytes", &self.stdout.len())
            .field("stderr_bytes", &self.stderr.len())
            .field("stdout_truncated", &self.stdout_truncated)
            .field("stderr_truncated", &self.stderr_truncated)
            .field("duration_ms", &self.duration_ms)
            .finish()
    }
}

impl ActionOutput {
    fn zeroize_output(&mut self) {
        use zeroize::Zeroize;

        self.stdout.zeroize();
        self.stderr.zeroize();
    }
}

impl Drop for ActionOutput {
    fn drop(&mut self) {
        self.zeroize_output();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ActionResponse {
    Success(ActionOutput),
    Error(ActionError),
}

impl ActionResponse {
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success(_))
    }
    pub fn output(&self) -> Option<&ActionOutput> {
        match self {
            Self::Success(output) => Some(output),
            Self::Error(_) => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionError {
    ActionNotFound {
        action_id: String,
    },
    ActionBlocked {
        action_id: String,
        reason: String,
    },
    Timeout {
        action_id: String,
        timeout_ms: u64,
    },
    SpawnFailed {
        action_id: String,
        program: String,
        reason: String,
    },
    ExitFailure {
        action_id: String,
        exit_code: i32,
        stderr: String,
    },
    CommunicationError {
        reason: String,
    },
    OutputTruncated {
        limit_bytes: usize,
    },
    Internal {
        reason: String,
    },
}

impl std::fmt::Debug for ActionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use ActionError::*;
        let mut debug = formatter.debug_struct("ActionError");
        match self {
            ActionNotFound { action_id } => debug.field("action_not_found", action_id),
            ActionBlocked { action_id, .. } => debug.field("action_blocked", action_id),
            Timeout {
                action_id,
                timeout_ms,
            } => debug
                .field("timeout", action_id)
                .field("timeout_ms", timeout_ms),
            SpawnFailed { action_id, .. } => debug.field("spawn_failed", action_id),
            ExitFailure {
                action_id,
                exit_code,
                stderr,
            } => debug
                .field("exit_failure", action_id)
                .field("exit_code", exit_code)
                .field("stderr_bytes", &stderr.len()),
            CommunicationError { reason } => {
                debug.field("communication_error_bytes", &reason.len())
            }
            OutputTruncated { limit_bytes } => debug.field("output_truncated_limit", limit_bytes),
            Internal { reason } => debug.field("internal_error_bytes", &reason.len()),
        };
        debug.finish()
    }
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ActionNotFound { action_id } => write!(f, "action '{action_id}' not found"),
            Self::ActionBlocked { action_id, reason } => {
                write!(f, "action '{action_id}' blocked: {reason}")
            }
            Self::Timeout {
                action_id,
                timeout_ms,
            } => write!(f, "action '{action_id}' timed out after {timeout_ms} ms"),
            Self::SpawnFailed {
                action_id,
                program,
                reason,
            } => write!(
                f,
                "action '{action_id}' (program: {program}) spawn failed: {reason}"
            ),
            Self::ExitFailure {
                action_id,
                exit_code,
                stderr,
            } => write!(
                f,
                "action '{action_id}' exited with code {exit_code}: {stderr}"
            ),
            Self::CommunicationError { reason } => write!(f, "communication error: {reason}"),
            Self::OutputTruncated { limit_bytes } => write!(
                f,
                "action output exceeded the {limit_bytes}-byte IPC response limit and was omitted"
            ),
            Self::Internal { reason } => write!(f, "internal broker error: {reason}"),
        }
    }
}

impl std::error::Error for ActionError {}
