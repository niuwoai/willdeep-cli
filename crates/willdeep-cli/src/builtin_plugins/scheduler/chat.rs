use super::*;
use uuid::Uuid;
use willdeep_core::{tools::ScheduleHost, types::ToolDefinition};

/// Only interactive root conversations receive the full set of tools.
/// Unattended runs can finish their own goal but cannot create more schedules.
pub(crate) struct ChatScheduler {
    scheduler: Scheduler,
    session: Uuid,
    turn: Uuid,
    running_task: Option<Uuid>,
}

const COMPLETE: &str = "complete_scheduled_task";
const HOST_FIELDS: [&str; 4] = ["workspace", "profile", "model", "approval_mode"];

impl ChatScheduler {
    pub(crate) fn for_origin(
        home: &std::path::Path,
        workspace: &std::path::Path,
        session: Uuid,
        turn: Uuid,
        origin: &str,
    ) -> Option<Self> {
        let running_task = if origin.starts_with("web:") {
            None
        } else {
            let (task, run) = origin.strip_prefix("schedule:")?.split_once(':')?;
            Uuid::parse_str(run).ok()?;
            Some(Uuid::parse_str(task).ok()?)
        };
        Some(Self {
            scheduler: Scheduler::new(home.to_owned(), Some(workspace.to_owned())),
            session,
            turn,
            running_task,
        })
    }

    fn bind(&self, name: &str, args: &mut Value) -> Result<(), String> {
        let fields = args.as_object_mut().ok_or("expected schedule arguments")?;
        if fields
            .keys()
            .any(|key| key.starts_with('_') || HOST_FIELDS.contains(&key.as_str()))
        {
            return Err("schedule scope and permissions are supplied by the host".into());
        }
        if let Some(task) = self.running_task {
            if name != COMPLETE || fields.get("task_id") != Some(&json!(task)) {
                return Err("a scheduled run can only complete its own task".into());
            }
        }
        fields.insert("_session_id".into(), json!(self.session));
        Ok(())
    }
}

#[async_trait]
impl ScheduleHost for ChatScheduler {
    fn definitions(&self) -> Vec<ToolDefinition> {
        self.scheduler
            .tools()
            .into_iter()
            .filter_map(|tool| {
                let name = tool["name"].as_str()?;
                if self.running_task.is_some() && name != COMPLETE {
                    return None;
                }
                let mut parameters = tool["inputSchema"].clone();
                let properties = parameters["properties"].as_object_mut()?;
                for field in HOST_FIELDS {
                    properties.remove(field);
                }
                Some(ToolDefinition {
                    name: name.to_owned(),
                    parameters,
                    description: tool["description"].as_str()?.to_owned(),
                })
            })
            .collect()
    }

    async fn execute(
        &self,
        name: &str,
        mut args: Value,
        request_id: Uuid,
    ) -> Result<String, String> {
        self.bind(name, &mut args)?;
        let scheduler = Scheduler {
            home: self.scheduler.home.clone(),
            default_workspace: self.scheduler.default_workspace.clone(),
            // Providers may reuse tool call IDs in different turns.
            request_id: Some(Uuid::new_v5(&self.turn, request_id.as_bytes())),
        };
        if name == COMPLETE && self.running_task.is_none() {
            scheduler.scoped_task(&args).await?;
        }
        scheduler.invoke(name, args).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_parent_offers_native_tools_without_an_installed_plugin() {
        let workspace = std::env::temp_dir();
        let session = Uuid::new_v4();
        let chat = ChatScheduler::for_origin(
            &workspace.join(session.to_string()),
            &workspace,
            session,
            Uuid::new_v4(),
            crate::client_identity(crate::Surface::Web),
        )
        .unwrap();
        let tools = chat.definitions();
        for name in [
            "schedule_task",
            "list_scheduled_tasks",
            "manage_scheduled_task",
            "get_scheduled_task_history",
            COMPLETE,
        ] {
            assert!(tools.iter().any(|tool| tool.name == name));
        }
        let mut args =
            json!({"prompt":"汇总当天进度","weekdays_at":"09:00","timezone":"Asia/Shanghai"});
        chat.bind("schedule_task", &mut args).unwrap();
        let task = chat.scheduler.draft(&args).unwrap();
        assert_eq!(task.origin_session_id, Some(session));
        assert!(task.settings.continue_in_session);
        assert_eq!(task.workspace, workspace);
        for field in [
            "_workspace",
            "_session_id",
            "workspace",
            "approval_mode",
            "model",
            "profile",
        ] {
            assert!(
                chat.bind("schedule_task", &mut json!({field:"other"}))
                    .is_err()
            );
        }
    }

    #[test]
    fn scheduled_turn_cannot_reschedule_or_finish_another_task() {
        let root = std::env::temp_dir();
        let id = Uuid::new_v4();
        let session = Uuid::new_v4();
        let origin = format!("schedule:{id}:{}", Uuid::new_v4());
        let chat =
            ChatScheduler::for_origin(&root, &root, session, Uuid::new_v4(), &origin).unwrap();
        assert_eq!(chat.definitions().len(), 1);
        assert!(chat.bind("schedule_task", &mut json!({})).is_err());
        assert!(
            chat.bind(COMPLETE, &mut json!({"task_id":session}))
                .is_err()
        );
        assert!(chat.bind(COMPLETE, &mut json!({"task_id":id})).is_ok());
        assert!(
            ChatScheduler::for_origin(&root, &root, session, Uuid::new_v4(), "automation:fixture")
                .is_none()
        );
    }
}
