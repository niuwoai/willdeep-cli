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
        match self
            .interact(InteractionKind::Approval {
                description: description.to_owned(),
                always_allow_available,
                allow_delayed_review,
            })
            .await
        {
            Ok(InteractionResolution::AllowOnce) => ApprovalDecision::AllowOnce,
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
