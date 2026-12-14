use super::{InteractionKind, InteractionResolution, RuntimeApprover};
use async_trait::async_trait;
use willdeep_core::{ApprovalDecision, Approver, UserQuestion};

#[async_trait]
impl Approver for RuntimeApprover {
    async fn approve(&self, description: &str, always_allow_available: bool) -> ApprovalDecision {
        self.approve_with_review(description, always_allow_available, false)
            .await
    }

    async fn approve_with_review(
        &self,
        description: &str,
        always_allow_available: bool,
        allow_delayed_review: bool,
    ) -> ApprovalDecision {
        self.approve_with_scope(
            description,
            always_allow_available,
            allow_delayed_review,
            false,
        )
        .await
    }

    async fn approve_with_scope(
        &self,
        description: &str,
        always_allow_available: bool,
        allow_delayed_review: bool,
        task_allow_available: bool,
    ) -> ApprovalDecision {
        match self
            .interact(InteractionKind::Approval {
                description: description.to_owned(),
                always_allow_available,
                task_allow_available,
                allow_delayed_review,
            })
            .await
        {
            Ok(InteractionResolution::AllowOnce) => ApprovalDecision::AllowOnce,
            Ok(InteractionResolution::AllowTask)
                if task_allow_available && always_allow_available =>
            {
                ApprovalDecision::AllowTask
            }
            Ok(InteractionResolution::AlwaysAllow) if always_allow_available => {
                ApprovalDecision::AlwaysAllow
            }
            _ => ApprovalDecision::Deny,
        }
    }

    async fn ask_user(&self, request: UserQuestion) -> Option<String> {
        match self
            .interact(InteractionKind::Question {
                question: request.question,
                options: request.options,
                multi_select: request.multi_select,
            })
            .await
        {
            Ok(InteractionResolution::Answer(answer)) => answer,
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::validate_resolution;

    #[test]
    fn task_approval_needs_explicit_scoped_offer() {
        let mut wire = serde_json::json!({
            "type": "approval", "description": "npm test", "always_allow_available": true
        });
        let valid = |wire: &serde_json::Value| {
            let kind: InteractionKind = serde_json::from_value(wire.clone()).unwrap();
            validate_resolution(&kind, &InteractionResolution::AllowTask).is_ok()
        };
        assert!(!valid(&wire));
        wire["task_allow_available"] = true.into();
        assert!(valid(&wire));
        wire["always_allow_available"] = false.into();
        assert!(!valid(&wire));
    }
}
