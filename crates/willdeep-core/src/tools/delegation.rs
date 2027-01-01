//! A persisted delegation cap is independent of mutable approval preferences.
use super::*;

// Extend the existing parent-only catalog without duplicating its entries.
pub(crate) const PARENT_ONLY_TOOLS: &[&str] = &{
    let inherited = super::agent_control::PARENT_ONLY_TOOLS;
    let mut tools = [""; super::agent_control::PARENT_ONLY_TOOLS.len() + 8];
    let mut index = 0;
    while index < inherited.len() {
        tools[index] = inherited[index];
        index += 1;
    }
    tools[index] = "configuration_read";
    tools[index + 1] = "configuration_write";
    tools[index + 2] = "plugin_settings_read";
    tools[index + 3] = "plugin_settings_write";
    tools[index + 4] = "rename_instance";
    tools[index + 5] = "browser";
    tools[index + 6] = "save_artifacts";
    tools[index + 7] = "show_image";
    tools
};

fn child_mutation(name: &str) -> bool {
    matches!(
        name,
        "start_session" | "continue_session" | "retry_session_task" | "propose_session_maintenance"
    )
}

fn child_read_tool(name: &str) -> bool {
    matches!(
        name,
        "read_tool_output"
            | "list_skills"
            | "read_skill"
            | "search_files"
            | "grep_files"
            | "read_file"
            | "view_image"
            | "list_directory"
            | "get_job_output"
            | "tool_status"
            | "web_search_status"
            | "ask_user"
            | "update_plan"
    )
}

fn verification_degraded_read_tool(name: &str) -> bool {
    matches!(
        name,
        "read_tool_output"
            | "list_skills"
            | "read_skill"
            | "search_files"
            | "grep_files"
            | "read_file"
            | "view_image"
            | "show_image"
            | "list_directory"
            | "git_status"
            | "git_diff"
            | "git_log"
            | "git_blame"
            | "list_worktrees"
            | "workspace_verification_status"
            | "get_job_output"
            | "tool_status"
            | "web_search_status"
            | "web_search"
            | "web_fetch"
            | "ask_user"
            | "update_plan"
            | "board_read"
            | "list_mcp_tools"
            | "list_workspace_sessions"
            | "list_authorized_projects"
            | "read_session_messages"
            | "get_session_task"
            | "configuration_read"
            | "plugin_settings_read"
            | "agent_library_read"
            | "list_scheduled_tasks"
            | "get_scheduled_task_history"
            | "list_agent_recoveries"
    )
}

impl ToolRegistry {
    /// This ceiling survives changing either shared approval handle to FullAccess.
    pub fn with_delegation_read_only(mut self) -> Self {
        self.delegation_read_only = true;
        self.delegation_hints = false;
        self.hooks = HookRegistry::default();
        self.host_services = super::host_tools::HostServices::default();
        self.artifact_sink = None;
        // 子 Agent 干活范围被收窄成工作区读写，插件声明工具（可能改插件状态）
        // 不带给它。
        self.declared_tools = None;
        self
    }

    pub(crate) fn delegation_read_only(&self) -> bool {
        self.delegation_read_only
    }

    pub(crate) fn policy_allows_tool(&self, name: &str) -> bool {
        (!self.delegation_read_only || child_read_tool(name))
            && (!self.is_verification_write_blocked() || verification_degraded_read_tool(name))
            && !(self.parent_approval_mode.is_some()
                && (super::schedules::is_schedule_tool(name) || matches!(
                    name,
                    "configuration_read"
                        | "configuration_write"
                        | "plugin_settings_read"
                        | "plugin_settings_write"
                        | "browser"
                        | "save_artifacts"
                        | "show_image"
                )))
            // Configuration apply validates its saved plan before the read-only denial.
            && !(self.approval_mode() == ApprovalMode::ReadOnly
                && (child_mutation(name)
                    || super::schedules::is_schedule_mutation(name)
                    || matches!(
                        name,
                        "rename_instance"
                            | "run_command"
                            | "monitor"
                            | "create_file"
                            | "edit_file"
                            | "file_changes"
                            | "lsp"
                            | "ast_grep"
                            | "browser"
                            | "create_worktree"
                            | "call_mcp_tool"
                            | "agent_library_manage"
                            | "workflow_control"
                            | "plugin_settings_write"
                            | "save_artifacts"
                    )
                    || self.mcp.handles(name)
                    || self.declared_tools_handles(name)
            ))
    }

    pub(crate) fn check_tool_policy(&self, name: &str) -> Result<(), ToolError> {
        if !self.delegation_read_only
            && self.is_verification_write_blocked()
            && !verification_degraded_read_tool(name)
        {
            return Err(ToolError::VerificationDegraded {
                tool: name.to_owned(),
                reason: self.verification_write_blocked_reason().unwrap_or_else(|| {
                    "workspace Git verification snapshot is unavailable".to_owned()
                }),
            });
        }
        if !self.policy_allows_tool(name) {
            return Err(ToolError::ReadOnlyPolicy(name.to_owned()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
