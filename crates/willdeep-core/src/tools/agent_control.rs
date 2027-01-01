//! `send_agent_message` / `stop_agent` 的工具定义与审计。
//!
//! 执行在 Agent 层（`agent/messaging.rs`）：只有持有子 Agent 目录的主 Agent 才
//! 能动它们。这里只放模型看到的定义，以及「不需要审批、但要留痕」的那一笔。

use super::*;

/// 只给主 Agent 的工具。子 Agent 的工具面按工种白名单构建，这份名单在构建时
/// 再剔一遍：白名单写错了也不会把派工或指挥别的 Worker 的能力交给 Worker。
pub(crate) const PARENT_ONLY_TOOLS: &[&str] = &[
    "spawn_agent",
    "continue_agent",
    "send_agent_message",
    "stop_agent",
    "resume_agent",
    "list_agent_recoveries",
    "update_plan",
    "await_agents",
    "workflow_read",
    "workflow_control",
    "schedule_task",
    "list_scheduled_tasks",
    "manage_scheduled_task",
    "get_scheduled_task_history",
    "complete_scheduled_task",
    "agent_library_read",
    "agent_library_manage",
    "start_session",
    "continue_session",
    "retry_session_task",
    "get_session_task",
    "propose_session_maintenance",
];

/// `await_agents` 的默认与最长等待（秒）。
pub const DEFAULT_AWAIT_SECONDS: u64 = 600;
pub const MAX_AWAIT_SECONDS: u64 = 1_800;

/// Session plans are available to the parent; goal criteria still require /goal.
pub(crate) fn update_plan_definition() -> ToolDefinition {
    definition(
        "update_plan",
        "Create or update a dependency-aware session plan when requested or when substantive milestones need coordination or tracking. Skip this tool for routine operations like a scoped Git commit, even if they take several commands. Returns ready, running and waiting step ids. \
Use merge=true for partial updates by stable id; omitted fields keep their values. New steps require a title. \
Start independent ready steps concurrently using available background workers/read tools, subject to permissions, budgets and resource conflicts. \
Mark work in_progress when starting it, and done only after verifying its result. Dependencies must all be done before a step starts or finishes. \
Only with an active /goal: revise goal_statement when the human changes the objective in chat, record acceptance criteria, mark criteria done with evidence_ref, or record what blocks the goal. A goal_statement revision never turns goal mode on or resets its budget; replace the acceptance criteria and steps to match. \
The goal can only be declared complete when every acceptance criterion has a valid runtime evidence_ref for the current session, goal and workspace snapshot, and no delegated worker is still running. \
Define concrete, checkable criteria early. Copy evidence_ref from the [goal-evidence] receipt of a real verification; evidence is optional explanation only. Text, file paths, test names and self-reported human observations cannot prove completion. \
All fields are optional; only the fields you pass change. No approval is needed.",
        json!({"type":"object","properties":{
            "goal_statement":{"type":"string","minLength":1,"maxLength":4000,"description":"Revise the wording of an already active /goal after the human changes it in chat. Cannot enable or disable goal mode. Previous acceptance evidence is cleared on change."},
            "criteria":{"type":"array","maxItems":24,"items":{"type":"string"},"description":"Replace the full list of acceptance criteria. A criterion keeps its done state and evidence only when its text is unchanged; any change in wording starts that criterion over as not done."},
            "checklist":{"type":"array","items":{"type":"object","properties":{
                "index":{"type":"integer","minimum":1,"description":"1-based criterion number."},
                "done":{"type":"boolean"},
                "evidence":{"type":"string","description":"Optional explanation of how the referenced record supports this criterion; never proof by itself."},
                "evidence_ref":{"type":"string","description":"Required when done is true. Exact reference from a runtime [goal-evidence] receipt; must still resolve to successful evidence on the current snapshot."}
            },"required":["index","done"],"additionalProperties":false}},
            "merge":{"type":"boolean","description":"true: update steps by id and append new ids; false or omitted: replace the full step plan."},
            "steps":{"type":"array","maxItems":24,"items":{"type":"object","properties":{
                "id":{"type":"string","description":"Stable step id such as s1; required when merge is true."},
                "title":{"type":"string"},
                "status":{"type":"string","enum":["pending","in_progress","done","skipped","failed","blocked"]},
                "note":{"type":"string"},
                "job_id":{"type":"string","description":"Exact owned background shell job implementing this entire step. Runtime derives completion/failure from the job. Empty string clears the binding. Prefer run_command(plan_step_id=...) to bind on launch."},
                "depends_on":{"type":"array","items":{"type":"string"},"description":"Stable ids of prerequisite steps. All must be done; no cycles. Omitted on merge preserves dependencies."}
            },"additionalProperties":false}},
            "blocked_reason":{"type":"string","description":"What currently blocks progress; an empty string clears it."}
        },"additionalProperties":false}),
    )
}

/// `send_agent_message` 的正文上限（字符）。超出直接报错，不截断。
pub const MAX_AGENT_MESSAGE_CHARS: usize = 4_000;

pub(super) fn definitions() -> [ToolDefinition; 4] {
    [
        definition(
            "continue_agent",
            "Give a completed background Agent a new task in the same conversation and original approved workspace/write scope. Creates a new queued run; never interrupts a running Agent. Use send_agent_message for a running Agent. An optional request_id UUID makes retries idempotent.",
            json!({"type":"object","properties":{
                "agent_id":{"type":"string","description":"Original Agent UUID, not its background task handle."},
                "message":{"type":"string","description":"New bounded task; original permissions and verifier remain in force."},
                "request_id":{"type":"string","description":"Optional stable UUID for this continuation."}
            },"required":["agent_id","message"],"additionalProperties":false}),
        ),
        definition(
            "await_agents",
            "Wait for background subagents this session started with spawn_agent to finish, then return their reports together. \
This is how parallel work joins: dispatch independent workers in the default background mode, then keep working or call await_agents when you need their reports. \
Omit agent_ids to wait for every still-running background subagent of this session. Returns when all targets have finished or the timeout passes; \
on timeout it lists which workers are still running. Reports returned here are not delivered again as notices. No approval is needed.",
            json!({"type":"object","properties":{
                "agent_ids":{"type":"array","items":{"type":"string"},"description":"agent_id values (or background_task handles) returned by spawn_agent. Omit to wait for all running ones."},
                "timeout_seconds":{"type":"integer","minimum":1,"maximum":MAX_AWAIT_SECONDS,"description":"Default 600."}
            },"additionalProperties":false}),
        ),
        definition(
            "send_agent_message",
            "Send an additional instruction to a running background subagent that this session started with spawn_agent. It is delivered at the child's next turn boundary and does not interrupt its current step. The message may be at most 4000 characters; longer messages are rejected, never truncated. No approval is needed; every call is audited.",
            json!({"type":"object","properties":{
                "agent_id":{"type":"string","description":"The agent_id returned by spawn_agent (the background_task handle is also accepted)."},
                "message":{"type":"string","description":"Instruction for the child, at most 4000 characters."}
            },"required":["agent_id","message"],"additionalProperties":false}),
        ),
        definition(
            "stop_agent",
            "Stop a running background subagent that this session started with spawn_agent. Its report is still delivered, with status killed. No approval is needed; every call is audited.",
            json!({"type":"object","properties":{
                "agent_id":{"type":"string","description":"The agent_id returned by spawn_agent (the background_task handle is also accepted)."}
            },"required":["agent_id"],"additionalProperties":false}),
        ),
    ]
}

impl ToolRegistry {
    /// 给子 Agent 发消息、停子 Agent 不弹审批，但照样写进审批审计
    /// （CLI 是 `~/.willdeep/approvals.jsonl`），与命令审批同一格式。
    pub(crate) fn audit_agent_control(&self, action: &str, detail: String) {
        self.report_approval(action, ApprovalSource::NotRequired, detail);
    }
}
