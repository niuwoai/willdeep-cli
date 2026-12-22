//! Agent-level verification state lifecycle: deduplicated event emission,
//! runtime context injection, and automatic mid-session recovery.

use super::*;

impl Agent {
    pub(super) async fn emit_verification_state_if_changed(
        &self,
        state: &crate::VerificationState,
    ) {
        let fingerprint = state.notification_fingerprint();
        let should_emit = {
            let mut guard = self
                .last_verification_notice
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if state.is_degraded_or_unavailable() {
                if guard.as_deref() != Some(fingerprint.as_str()) {
                    *guard = Some(fingerprint);
                    true
                } else {
                    false
                }
            } else {
                guard.take().is_some()
            }
        };
        if should_emit {
            self.sink
                .emit(AgentEvent::VerificationStateChanged {
                    state: state.clone(),
                })
                .await;
        }
    }

    pub(super) async fn sync_verification_transition(
        &self,
        state: &crate::VerificationState,
        was_degraded: &mut bool,
        definitions: &mut Vec<crate::types::ToolDefinition>,
        verification_baseline: &mut Option<String>,
    ) {
        self.emit_verification_state_if_changed(state).await;
        let now_degraded = state.is_degraded_or_unavailable();
        if now_degraded != *was_degraded {
            *was_degraded = now_degraded;
            *definitions = self.request_definitions();
        }
        if verification_baseline.is_none()
            && let Some(trusted) = state.trusted_snapshot_id()
        {
            *verification_baseline = Some(trusted.to_owned());
        }
    }

    pub(super) fn append_verification_runtime_context(&self, runtime_context: &mut String) {
        if let Some(context) = self
            .tools
            .current_verification_state()
            .as_ref()
            .and_then(crate::VerificationState::to_model_runtime_context)
        {
            runtime_context.push_str("\n\n");
            runtime_context.push_str(&context);
        }
    }

    pub(super) fn check_degraded_external_route(
        &self,
        explicit_executors: &[&str],
    ) -> Result<bool, AgentError> {
        if !self.tools.is_verification_degraded() {
            return Ok(false);
        }
        if !explicit_executors.is_empty() {
            let reason = self
                .tools
                .verification_degraded_reason()
                .unwrap_or_else(|| "workspace Git verification is unavailable".to_owned());
            return Err(AgentError::SubagentBlocked(format!(
                "workspace verification is degraded ({reason}); external executor dispatch ({}) is blocked until Git verification recovers",
                explicit_executors.join(", ")
            )));
        }
        Ok(true)
    }
}
