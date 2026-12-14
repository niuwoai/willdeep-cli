use super::*;
use serde::Deserialize;

#[cfg(test)]
mod ownership_tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResumeArgs {
    agent_id: uuid::Uuid,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_arguments_cannot_replace_the_original_task() {
        let call = ToolCall { id: "resume".into(), name: "resume_agent".into(), arguments: serde_json::json!({"agent_id":uuid::Uuid::new_v4(),"prompt":"replace original constraints"}).to_string() };
        assert!(parse::<ResumeArgs>(&call).is_err());
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    after_id: Option<uuid::Uuid>,
}

fn parse<T: serde::de::DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_str(&call.arguments).map_err(|source| ToolError::InvalidArguments {
        tool: call.name.clone(),
        source,
    })
}

impl Agent {
    pub(super) fn restore_team_for_execution(
        &self,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AgentError>> {
        // 恢复会启动 Worker，Worker 又调用 Agent；装箱打断异步 Future 类型递归。
        Box::pin(async {
            self.team_recovery
                .get_or_try_init(|| async {
                    if let Some(catalog) = &self.subagents {
                        catalog
                            .restore_queued_runs_checked(|run| {
                                self.tools
                                    .allows_workflow_recovery(run)
                                    .map(Some)
                                    .map_err(|error| AgentError::Checkpoint(error.to_string()))
                            })
                            .await?;
                    }
                    Ok::<(), AgentError>(())
                })
                .await?;
            Ok(())
        })
    }

    pub(super) async fn execute_recovery_tool(
        &self,
        call: &ToolCall,
    ) -> Option<Result<String, ToolError>> {
        if !matches!(
            call.name.as_str(),
            "resume_agent" | "list_agent_recoveries" | "continue_agent"
        ) {
            return None;
        }
        let Some(catalog) = &self.subagents else {
            return Some(Err(ToolError::UnknownTool(call.name.clone())));
        };
        Some(
            async {
                let result = if call.name == "continue_agent" {
                    #[derive(serde::Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct ContinueArgs { agent_id: uuid::Uuid, message: String, request_id: Option<uuid::Uuid> }
                    let args = parse::<ContinueArgs>(call)?;
                    let request_id = args.request_id.unwrap_or_else(|| uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, call.id.as_bytes()));
                    catalog.continue_background_agent(args.agent_id, &args.message, request_id).await
                        .map(|run| serde_json::json!({"agent_id":run.agent_id,"run_id":run.id,"status":run.status}).to_string())
                } else if call.name == "resume_agent" {
                    Box::pin(
                        catalog.resume_foreground_agent(parse::<ResumeArgs>(call)?.agent_id),
                    )
                    .await
                } else {
                    catalog.list_agent_recoveries(parse::<ListArgs>(call)?.after_id)
                };
                result.map_err(|error| ToolError::Network(error.to_string()))
            }
            .await,
        )
    }
}
