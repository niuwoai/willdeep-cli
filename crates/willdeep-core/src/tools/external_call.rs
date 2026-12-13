//! Bound total time awaiting a plugin, including queuing, writes and callbacks.
//! Dropping the client future does not undo effects on the remote server.
use super::{ToolError, ToolRegistry};
use crate::mcp::McpError;
use std::time::Duration;

const EXTERNAL_CALL_LIMIT: Duration = Duration::from_secs(600);

impl ToolRegistry {
    pub(super) async fn await_external_call(
        &self,
        name: &str,
        call: impl Future<Output = Result<String, McpError>>,
    ) -> Result<String, ToolError> {
        let budget = self
            .remaining_execution_time()
            .map_or(EXTERNAL_CALL_LIMIT, |left| left.min(EXTERNAL_CALL_LIMIT));
        if budget.is_zero() {
            return Err(ToolError::HookDenied(
                "Run budget exhausted before dispatching external tool".into(),
            ));
        }
        tokio::time::timeout(budget, call)
            .await
            .map_err(|_| McpError::Timeout(name.to_owned()))?
            .map_err(ToolError::Mcp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn plugin_wait_observes_parent_budget_and_never_polls_after_deadline() {
        let registry =
            ToolRegistry::new(std::env::temp_dir(), crate::tools::ApprovalMode::Smart).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(30);
        registry.set_execution_deadline(Some(deadline));
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            registry.await_external_call("slow", std::future::pending()),
        )
        .await
        .unwrap();
        assert!(matches!(result, Err(ToolError::Mcp(McpError::Timeout(_)))));
        let result = registry
            .await_external_call("late", async { panic!("tool was started") })
            .await;
        assert!(matches!(result, Err(ToolError::HookDenied(_))));
    }
}
