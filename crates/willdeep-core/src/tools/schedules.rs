//! Session-bound scheduling uses the same permission checks as other parent tools.
use super::*;
use serde_json::Value;

#[async_trait]
pub trait ScheduleHost: Send + Sync {
    fn definitions(&self) -> Vec<ToolDefinition>;
    async fn execute(
        &self,
        name: &str,
        arguments: Value,
        request_id: uuid::Uuid,
    ) -> Result<String, String>;
}

pub(super) fn is_schedule_mutation(name: &str) -> bool {
    matches!(
        name,
        "schedule_task" | "manage_scheduled_task" | "complete_scheduled_task"
    )
}

pub(super) fn is_schedule_tool(name: &str) -> bool {
    is_schedule_mutation(name)
        || matches!(name, "list_scheduled_tasks" | "get_scheduled_task_history")
}

impl ToolRegistry {
    pub fn with_schedule_host(mut self, host: Arc<dyn ScheduleHost>) -> Self {
        if !self.delegation_read_only && self.parent_approval_mode.is_none() {
            self.host_services.schedules = Some(host);
        }
        self
    }

    pub(super) async fn schedule_tool(&self, call: &ToolCall) -> Result<String, ToolError> {
        let host = self
            .host_services
            .schedules
            .as_ref()
            .filter(|_| self.allows_agent_tool(&call.name))
            .ok_or_else(|| ToolError::UnknownTool(call.name.clone()))?;
        let args: Value = parse(call)?;
        let definition = host
            .definitions()
            .into_iter()
            .find(|tool| tool.name == call.name)
            .ok_or_else(|| ToolError::UnknownTool(call.name.clone()))?;
        validate_arguments(call, &args, &definition.parameters)?;
        if is_schedule_mutation(&call.name) {
            let description = crate::judge::redact_credentials(&format!("{} {}", call.name, args));
            if !self.allowed_by_full_access(&description) {
                self.require_approval(&description, false).await?;
            }
            self.check_tool_policy(&call.name)?;
        }
        let scope = format!(
            "{}:{}:{}",
            self.session_id.as_deref().unwrap_or_default(),
            call.name,
            call.id
        );
        let request_id = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, scope.as_bytes());
        host.execute(&call.name, args, request_id)
            .await
            .map_err(|reason| invalid(call, &reason))
    }
}

fn validate_arguments(call: &ToolCall, args: &Value, schema: &Value) -> Result<(), ToolError> {
    let fields = args
        .as_object()
        .ok_or_else(|| invalid(call, "expected an object"))?;
    for (key, value) in fields {
        let spec = &schema["properties"][key];
        let valid = match spec["type"].as_str() {
            Some("string") => value.is_string(),
            Some("integer") => value.is_u64(),
            _ => false,
        };
        if !valid {
            return Err(invalid(call, "unknown field or invalid value type"));
        }
    }
    for required in schema["required"].as_array().into_iter().flatten() {
        if !fields.contains_key(required.as_str().unwrap_or_default()) {
            return Err(invalid(call, "missing required schedule field"));
        }
    }
    Ok(())
}

fn invalid(call: &ToolCall, reason: &str) -> ToolError {
    ToolError::InvalidArguments {
        tool: call.name.clone(),
        source: <serde_json::Error as serde::de::Error>::custom(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture;
    #[async_trait]
    impl ScheduleHost for Fixture {
        fn definitions(&self) -> Vec<ToolDefinition> {
            ["schedule_task", "list_scheduled_tasks"]
                .into_iter()
                .map(|name| definition(name, "fixture", json!({"type":"object","properties":{}})))
                .collect()
        }
        async fn execute(&self, _: &str, _: Value, id: uuid::Uuid) -> Result<String, String> {
            Ok(id.to_string())
        }
    }

    fn registry(mode: ApprovalMode) -> ToolRegistry {
        ToolRegistry::new(std::env::temp_dir(), mode)
            .unwrap()
            .with_session_id(Some("session".into()))
            .with_schedule_host(Arc::new(Fixture))
    }

    fn create() -> ToolCall {
        ToolCall {
            id: "create".into(),
            name: "schedule_task".into(),
            arguments: "{}".into(),
        }
    }

    #[tokio::test]
    async fn read_only_and_child_sessions_cannot_schedule() {
        let read = registry(ApprovalMode::ReadOnly);
        assert!(
            read.definitions()
                .iter()
                .any(|t| t.name == "list_scheduled_tasks")
        );
        let child = registry(ApprovalMode::FullAccess).with_delegation_read_only();
        for tools in [read, child] {
            assert!(
                !tools
                    .definitions()
                    .iter()
                    .any(|t| t.name == "schedule_task")
            );
            assert!(matches!(
                tools.execute(&create()).await,
                Err(ToolError::ReadOnlyPolicy(_))
            ));
        }
    }

    #[tokio::test]
    async fn scheduling_requires_approval_and_replay_keeps_request_identity() {
        let strict = registry(ApprovalMode::Strict);
        assert!(matches!(
            strict.execute(&create()).await,
            Err(ToolError::ApprovalDenied(_))
        ));
        let tools = registry(ApprovalMode::FullAccess);
        let id = tools.schedule_tool(&create()).await.unwrap();
        assert_eq!(id, tools.schedule_tool(&create()).await.unwrap());
        let forged = ToolCall {
            arguments: json!({"_session_id":"other"}).to_string(),
            ..create()
        };
        assert!(tools.schedule_tool(&forged).await.is_err());
    }
}
