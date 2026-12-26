use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, Notify, RwLock, watch};

const STATE_SCHEMA: u32 = 1;
const TOKEN_HEADER: &str = "x-willdeep-token";
const SERVER_VERSION_HEADER: &str = "x-willdeep-version";
const REQUEST_ID_HEADER: &str = "x-willdeep-request-id";
const LOCK_STALE_AFTER_SECONDS: u64 = 10;
const LOCK_HEARTBEAT_SECONDS: u64 = 2;
const LOCK_RECOVERY_ATTEMPTS: usize = 120;
const CONTROL_SERVER_SHUTDOWN_GRACE_SECONDS: u64 = 5;
pub(crate) const DEFAULT_HANDOFF_TIMEOUT_SECONDS: u64 = 300;
/// 多久看一次「还有没有人用这个 Runtime」。
const IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// 连续这么久既没有客户端连接、也没有任何活，daemon 自己退出。
///
/// 评测、一次性的 `willdeep run` 会给各自的临时 home 拉起一个 daemon，而它是脱离
/// 进程组启动的，调用方的清理杀不到。没有这条退路，它会一直空转到机器重启，
/// 还攥着那个临时目录不让人删。窗口必须长过一次正常的模型往返，免得一轮正在
/// 进行的对话被当成没人用。
const IDLE_EXIT_AFTER: Duration = Duration::from_secs(15 * 60);

mod agent_control;
mod agent_store;
mod agent_team;
mod intake;
pub(crate) use intake::{IntakeService, TunnelStatus, pause_host_group, say_to_group};
pub(crate) mod web_app;
// 审计导出直接读 `agents.json`，不走 `AgentStore::open`：open 会把运行中的 Agent
// 标成中断并落盘，一个只读命令不能有这种副作用。
pub(crate) use agent_store::{RuntimeAgent as StoredAgent, load_agents};
mod approval_modes;
mod automation_control;
pub(crate) use automation_control::valid_automation_params;
mod child_sessions;
mod control_api;
pub(crate) mod credential_bridge;
pub(crate) mod desktop_presence;
mod detached_spawn;
pub(crate) mod diff_review;
mod event_stream;
mod goal_resume;
mod headless;
mod herdr;
mod idle_exit;
mod internal_transport;
mod local_transport;
pub(crate) mod mcp_automations;
pub(crate) mod mcp_server;
pub(crate) mod mcp_tokens;
mod mobile_cli;
mod mobile_gateway;
mod peer_client;
mod plugin_workflow;
pub(crate) mod production;
mod screenplay;
mod session_maintenance;
pub(crate) mod tui_presence;
pub(crate) use child_sessions::{
    ASSIGNMENT_ORIGIN as CHILD_ASSIGNMENT_ORIGIN, WAKE_ORIGIN as CHILD_RESULT_WAKE_ORIGIN,
    persisted_lineage as child_session_lineage, persisted_target_root as child_session_target_root,
    persisted_target_roots as child_session_target_roots, prepare_child_workspace_for_user_open,
};
pub(crate) use control_api::peer_sessions::WAKE_ORIGIN as PEER_WAKE_ORIGIN;
pub(crate) use peer_client::{PeerSessionClient, peer_operation};
const PEER_WAKE_WINDOW_SECONDS: u64 = 600;
const PEER_WAKE_MAXIMUM_TURNS: usize = 5;
mod schedule_client;
mod schedule_engine;
mod scheduler;
pub(crate) use schedule_client::{
    read_session_attachments, schedule_operation, schedule_policy, schedule_response,
};
mod deferred_gates;
pub(crate) mod project_api;
#[cfg(test)]
pub(crate) mod reasoning_test_support;
pub(crate) mod session_store;
mod steering;
mod tool_store;
pub(crate) mod tui_bridge;
pub(crate) mod turn_queue;
mod turn_scheduler;
mod upgrade_diagnostics;
mod workflows;
mod workspace_checkpoint;
mod workspace_store;
mod worktree_maintenance;
mod worktree_review;

use agent_control::AgentCommandStore;
pub(crate) use agent_control::{AgentCommandWatcher, start_agent_command_watcher};
use agent_store::{AgentStore, RuntimeAgentStatus};
use event_stream::EventLog;
pub(crate) use headless::{
    CONTINUE_TASK_ORIGIN, HeadlessRuntimeRequest, HeadlessRuntimeStatus, execute_headless_turn,
};
use local_transport::LocalTransportState;
pub use mobile_cli::MobileAction;
use mobile_cli::mobile_cli;
pub(crate) use mobile_cli::{mobile_disable, mobile_enable, mobile_status};
pub(crate) use tui_bridge::{
    RemoteGate, RemoteRuntimeEvent, RewindPoint, RuntimeSnapshot, answer_remote_question,
    cancel_remote_task, continue_remote_agent, delete_remote_session, ensure_runtime_session,
    export_remote_session, fork_remote_session, instruct_remote_agent, is_runtime_handoff,
    remote_active_turn, remote_agent_detail, remote_latest_turn, remote_rewind_points,
    remote_session_states, remote_task_diagnostics, remote_turn_session, rename_remote_session,
    resolve_remote_approval, retry_remote_agent, retry_remote_agent_with_model,
    revoke_remote_task_grants, rewind_remote_session, runtime_event_head, runtime_events,
    runtime_snapshot, search_remote_session_results, set_remote_session_archived,
    spawn_remote_agent, start_runtime_event_follower, steer_remote_turn, stop_remote_agent,
    stop_remote_turn, submit_runtime_turn, submit_runtime_turn_with_id,
    submit_runtime_turn_with_options, update_remote_session_approval_mode,
    update_remote_session_model, update_remote_session_provider,
    update_remote_session_reasoning_level,
};
pub(crate) use workspace_store::WorkspaceAccess;
pub(crate) use workspace_store::project_catalog::{RuntimeProject, SaveProject};
pub(crate) use workspace_store::{
    RuntimeWorkspace, WorkspaceApprovalError, activate_remote_workspace, ensure_remote_workspace,
    local_authorized_project_keys, local_authorized_project_target,
    remote_workspace_verification_status, remote_workspaces, set_remote_workspace_approval_mode,
    validate_local_project_root,
};
pub(crate) use worktree_review::{WorktreeReview, remote_merge, remote_review};

struct RuntimeEventSink {
    task_id: uuid::Uuid,
    session_id: Option<uuid::Uuid>,
    turn_id: Option<uuid::Uuid>,
    root_agent_id: uuid::Uuid,
    home: PathBuf,
    workspace: PathBuf,
    events: Arc<EventLog>,
    agents: Arc<AgentStore>,
    tools: Arc<tool_store::ToolStore>,
    diff_baselines: AsyncMutex<HashMap<String, (PathBuf, diff_review::DiffCapture)>>,
    child_workspaces: AsyncMutex<HashMap<uuid::Uuid, PathBuf>>,
}

impl RuntimeEventSink {
    async fn observe_diff(&self, event: &willdeep_core::AgentEvent) {
        use willdeep_core::AgentEvent;
        if let AgentEvent::SubagentStarted { id, workspace, .. } = event {
            self.child_workspaces
                .lock()
                .await
                .insert(*id, workspace.clone());
            return;
        }
        let requested = match event {
            AgentEvent::ToolRequested(call) => Some((
                format!("root:{}", call.id),
                self.root_agent_id,
                call.name.clone(),
            )),
            AgentEvent::SubagentToolRequested { id, name } => {
                Some((format!("child:{id}"), *id, name.clone()))
            }
            _ => None,
        };
        if let Some((key, agent_id, tool)) = requested {
            if !tool_may_modify_workspace(&tool) {
                return;
            }
            let workspace = self.agent_workspace(agent_id).await;
            if let Ok(capture) = diff_review::capture_blocking(workspace.clone()).await {
                self.diff_baselines
                    .lock()
                    .await
                    .insert(key, (workspace, capture));
            }
            return;
        }
        let completed = match event {
            AgentEvent::ToolCompleted {
                call,
                output,
                is_error,
            } => Some((
                format!("root:{}", call.id),
                self.root_agent_id,
                call.name.clone(),
                diff_review::confirmed_write_paths(&call.name, output, *is_error),
            )),
            AgentEvent::SubagentToolCompleted { id, name, .. } => {
                Some((format!("child:{id}"), *id, name.clone(), Vec::new()))
            }
            _ => None,
        };
        let Some((key, agent_id, tool, confirmed_paths)) = completed else {
            return;
        };
        if !tool_may_modify_workspace(&tool) {
            return;
        }
        let Some((workspace, before)) = self.diff_baselines.lock().await.remove(&key) else {
            return;
        };
        if let Err(error) = diff_review::record_tool_attribution(
            &self.home,
            before,
            &workspace,
            diff_review::AttributionContext {
                session_id: self.session_id,
                turn_id: self.turn_id,
                task_id: self.task_id,
                agent_id,
                tool,
                confirmed_paths,
            },
        )
        .await
        {
            eprintln!(
                "record Diff attribution for task {}: {error:#}",
                self.task_id
            );
        }
    }

    async fn agent_workspace(&self, agent_id: uuid::Uuid) -> PathBuf {
        if agent_id == self.root_agent_id {
            return self.workspace.clone();
        }
        self.child_workspaces
            .lock()
            .await
            .get(&agent_id)
            .cloned()
            .unwrap_or_else(|| self.workspace.clone())
    }
}

fn tool_may_modify_workspace(name: &str) -> bool {
    matches!(
        name,
        "create_file"
            | "edit_file"
            | "file_changes"
            | "lsp"
            | "run_command"
            | "create_worktree"
            | "computer_use"
            | "call_mcp_tool"
    ) || name.starts_with("mcp__")
}

#[async_trait]
impl willdeep_core::EventSink for RuntimeEventSink {
    async fn emit(&self, event: willdeep_core::AgentEvent) {
        self.emit_sequenced(event).await;
    }

    /// 返回事件在 `events.ndjson` 里的序号：用量账本的实时行据此填
    /// `event_sequence`，回填才认得出哪些调用已经记过。
    async fn emit_sequenced(&self, event: willdeep_core::AgentEvent) -> Option<u64> {
        if let Err(error) = tool_store::observe(
            &self.tools,
            self.session_id,
            self.turn_id,
            self.task_id,
            self.root_agent_id,
            event.unscoped(),
        ) {
            eprintln!("record Tool activity for task {}: {error:#}", self.task_id);
        }
        self.observe_diff(event.unscoped()).await;
        let line = crate::agent_event_json(event).to_string();
        if self
            .agents
            .apply_harness_event(self.task_id, &line)
            .is_err()
        {
            return None;
        }
        self.events
            .append("task.output", format!("task_id={} {line}", self.task_id))
            .ok()
            .map(|event| event.sequence)
    }
}

mod commands;
pub(crate) use commands::runtime_operation;
pub use commands::{DaemonAction, SessionAction, handle_session};
pub(crate) use commands::{
    UnsupportedChildOperation, child_operation, child_operation_in_language,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct DaemonState {
    schema: u32,
    version: String,
    pid: u32,
    address: SocketAddr,
    token: String,
    started_at: u64,
    #[serde(default)]
    local_transport: Option<LocalTransportState>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DaemonLock {
    token: String,
    created_at: u64,
}

#[derive(Clone)]
struct ServerState {
    home: PathBuf,
    token: String,
    started_at: u64,
    shutdown: watch::Sender<bool>,
    events: Arc<EventLog>,
    tasks: Arc<TaskManager>,
    agents: Arc<AgentStore>,
    agent_commands: Arc<AgentCommandStore>,
    sessions: Arc<session_store::RuntimeSessionStore>,
    workspaces: Arc<workspace_store::WorkspaceStore>,
    diff_review_lock: Arc<tokio::sync::Mutex<()>>,
    idempotency: Arc<control_api::IdempotencyStore>,
    local_transport: Option<LocalTransportState>,
    tools: Arc<tool_store::ToolStore>,
    work_gate: Arc<RwLock<bool>>,
    /// 控制端点上还没结束的请求数。空闲自退靠它判断有没有客户端还连着。
    connections: idle_exit::ConnectionCounter,
    /// 事件内核的日志。控制面读它而不是读某个进程的内存——跑 Agent 的可能是
    /// 别的进程，日志是两者之间唯一的共享事实。代价是最多落后一次刷盘，这一
    /// 条写在 `RUNTIME_CONTROL_API.md` 里。
    kernel_store: willdeep_core::kernel_store::KernelStore,
    /// 手机中继。一台机器一个 Runtime、一个 room；TUI 的 `/mobile` 只是遥控它。
    mobile: Arc<mobile_gateway::MobileRelay>,
    web_app: Arc<web_app::WebAppService>,
    intake: Arc<intake::IntakeService>,
}

type RuntimeEvent = willdeep_runtime_protocol::RuntimeEvent;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum RuntimeTaskStatus {
    Queued,
    Running,
    Cancelling,
    WaitingApproval,
    WaitingAnswer,
    Completed,
    Partial,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RuntimeTask {
    pub(crate) id: uuid::Uuid,
    #[serde(default)]
    pub(crate) session_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub(crate) turn_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub(crate) agent_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub(crate) event_start_sequence: u64,
    status: RuntimeTaskStatus,
    workspace: PathBuf,
    profile: Option<String>,
    #[serde(default)]
    model: Option<String>,
    /// 打码 + 截断后的提示词前缀，进公共 DTO 当任务标识；见 `task_prompt_excerpt`。
    #[serde(default)]
    prompt_excerpt: Option<String>,
    /// 提交这一轮的客户端。审批要弹回发起端，而不是弹给所有打开着同一个会话
    /// 的端；旧记录没有这个字段，读回来是 `None`，按会话判定。
    #[serde(default)]
    pub(crate) origin_client: Option<String>,
    pid: Option<u32>,
    created_at: u64,
    started_at: Option<u64>,
    completed_at: Option<u64>,
    exit_code: Option<i32>,
    #[serde(default)]
    failure_domain: Option<willdeep_runtime_protocol::FailureDomain>,
    error: Option<String>,
}

/// 提示词进公共 Task DTO 前的摘要化。三道处理都不可省：凭据按命令审批
/// 同一套规则打码（用户完全可能把 token 粘进提示词）、空白压平（打码器
/// 顺手做了）、按**字符**截断防止在多字节中间切一刀。列表和 Inbox 详情
/// 要的是「认得出是哪个任务」，不是全文——全文仍是私有请求内容。
const TASK_PROMPT_EXCERPT_MAX_CHARS: usize = 120;

fn task_prompt_excerpt(prompt: &str) -> Option<String> {
    let redacted = willdeep_core::judge::redact_credentials(prompt);
    if redacted.is_empty() {
        return None;
    }
    let mut chars = redacted.chars();
    let excerpt: String = chars.by_ref().take(TASK_PROMPT_EXCERPT_MAX_CHARS).collect();
    Some(if chars.next().is_some() {
        format!("{excerpt}…")
    } else {
        excerpt
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SubmitTask {
    /// Internal execution lane: the visible Session remains `session_id`.
    #[serde(skip)]
    pub(crate) execution_session_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub(crate) team_control: Option<willdeep_runtime_protocol::agent_team::AgentTeamControl>,
    pub(crate) prompt: String,
    #[serde(default)]
    pub(crate) attachments: Vec<willdeep_core::MessageAttachment>,
    pub(crate) workspace: PathBuf,
    #[serde(skip)]
    pub(crate) workspace_access: Option<WorkspaceAccess>,
    /// 这一轮的审批档位句柄，由任务管理器持有另一半：会话中途切档时，正在跑
    /// 的这一轮下一次工具调用就按新档位判。
    #[serde(skip)]
    pub(crate) approval_handle: Option<willdeep_core::SharedApprovalMode>,
    /// 这一轮的插话收件箱，另一半同样由任务管理器持有：用户在本轮进行中说的话
    /// 经 `turn.steer` 送进来，下一次调模型前注入。
    #[serde(skip)]
    pub(crate) instruction_inbox: Option<std::sync::Arc<willdeep_core::AgentInstructionInbox>>,
    #[serde(skip)]
    pub(crate) workspace_skills: Option<Vec<String>>,
    #[serde(skip)]
    pub(crate) workspace_mcp_servers: Option<Vec<String>>,
    pub(crate) profile: Option<String>,
    #[serde(default)]
    pub(crate) model: Option<String>,
    #[serde(default)]
    pub(crate) reasoning_level: Option<String>,
    pub(crate) config: Option<PathBuf>,
    #[serde(default)]
    pub(crate) session_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub(crate) turn_id: Option<uuid::Uuid>,
    /// 谁提交的这一轮，见 `RuntimeTask::origin_client`。
    #[serde(default)]
    pub(crate) origin_client: Option<String>,
    #[serde(skip)]
    pub(crate) replay_existing_user_message: bool,
}

#[derive(Clone)]
pub(crate) struct RuntimeSubmitOptions {
    pub workspace: PathBuf,
    pub profile: Option<String>,
    pub model: Option<String>,
    pub config: Option<PathBuf>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct RuntimeConnection {
    url: String,
    token: String,
    task_id: uuid::Uuid,
}

impl RuntimeConnection {
    pub(crate) fn task_id(&self) -> uuid::Uuid {
        self.task_id
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum ApprovalArg {
    AllowOnce,
    /// If offered, repeat only this command offline in this directory until the task ends.
    AllowTask,
    Deny,
    AlwaysAllow,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum InteractionKind {
    Approval {
        description: String,
        always_allow_available: bool,
        #[serde(default)]
        task_allow_available: bool,
        #[serde(default)]
        allow_delayed_review: bool,
    },
    Question {
        question: String,
        options: Vec<String>,
        multi_select: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub(crate) enum InteractionResolution {
    AllowOnce,
    AllowTask,
    Deny,
    AlwaysAllow,
    Answer(Option<String>),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InteractionStatus {
    Pending,
    Resolved,
    Cancelled,
}

/// 一次等人拍板的交互及其结果。`pub(crate)` 是给 `audit_cmd` 读的：审计导出
/// 直接读 `runtime/interactions.json`，不经过 Runtime。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RuntimeInteraction {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) action_id: Option<uuid::Uuid>,
    #[serde(default)]
    pub(crate) parked: bool,
    #[serde(default)]
    pub(crate) foreground_since: Option<u64>,
    pub(crate) id: uuid::Uuid,
    pub(crate) task_id: uuid::Uuid,
    pub(crate) kind: InteractionKind,
    pub(crate) status: InteractionStatus,
    pub(crate) resolution: Option<InteractionResolution>,
    pub(crate) created_at: u64,
    pub(crate) resolved_at: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CreateInteraction {
    #[serde(default)]
    action_id: Option<uuid::Uuid>,
    kind: InteractionKind,
}

struct TaskManager {
    path: PathBuf,
    home: PathBuf,
    events: Arc<EventLog>,
    agents: Arc<AgentStore>,
    tools: Arc<tool_store::ToolStore>,
    sessions: Arc<session_store::RuntimeSessionStore>,
    workspaces: Arc<workspace_store::WorkspaceStore>,
    runtime_url: String,
    runtime_token: String,
    tasks: RwLock<HashMap<uuid::Uuid, RuntimeTask>>,
    persistence: AsyncMutex<()>,
    cancellations: Mutex<HashMap<uuid::Uuid, Arc<Notify>>>,
    approval_modes: approval_modes::LiveApprovalModes,
    /// 正在跑的任务各自的插话收件箱，`turn.steer` 按会话送达。
    steering: steering::SteeringInboxes,
    interactions_path: PathBuf,
    interactions: RwLock<HashMap<uuid::Uuid, RuntimeInteraction>>,
    interaction_waiters:
        Mutex<HashMap<uuid::Uuid, tokio::sync::oneshot::Sender<InteractionResolution>>>,
    turn_scheduler: tokio::sync::mpsc::UnboundedSender<uuid::Uuid>,
    herdr: Option<herdr::HerdrReporter>,
}

pub async fn handle(action: DaemonAction, cli: &crate::Cli) -> Result<()> {
    if matches!(&action, DaemonAction::BackgroundSupervisor) {
        return willdeep_core::run_background_supervisor().await;
    }
    let home = crate::config::willdeep_home()?;
    match action {
        DaemonAction::Start => start(&home, true, &print_progress).await,
        DaemonAction::Status => status(&home).await.map(print_progress),
        DaemonAction::Capabilities => capabilities_cli(&home).await,
        DaemonAction::Stop => stop(&home).await.map(print_progress),
        DaemonAction::Restart { timeout } => runtime_restart(
            &home,
            timeout,
            crate::administrative_language(cli)?,
            &print_progress,
        )
        .await
        .map(print_progress),
        DaemonAction::Upgrade { timeout, force } => upgrade(
            &home,
            timeout,
            HandoffMode::Upgrade { force },
            crate::administrative_language(cli)?,
            &print_progress,
        )
        .await
        .map(print_progress),
        DaemonAction::Logs { lines, follow } => logs(&home, lines, follow).await,
        DaemonAction::Submit {
            workspace,
            profile,
            model,
            config,
            prompt,
        } => submit(&home, workspace, profile, model, config, prompt).await,
        DaemonAction::Tasks => list_tasks(&home).await,
        DaemonAction::Task { id } => show_task(&home, id).await,
        DaemonAction::Agents => list_agents(&home).await,
        DaemonAction::Agent { id } => show_agent(&home, id).await,
        DaemonAction::AgentRuns { id, after } => {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &tui_bridge::remote_agent_runs(&home, id, after).await?
                )?
            );
            Ok(())
        }
        DaemonAction::AgentTeam { id } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&tui_bridge::remote_agent_team(&home, id).await?)?
            );
            Ok(())
        }
        DaemonAction::AgentMetrics { json, since } => {
            report_agent_metrics(&home, json, since.as_deref()).await
        }
        DaemonAction::AgentWorktreeReview { id } => worktree_review::review_cli(&home, id).await,
        DaemonAction::MergeAgentWorktree { id, review, yes } => {
            worktree_review::merge_cli(&home, id, review, yes).await
        }
        DaemonAction::WorktreesAudit => worktree_maintenance::audit_cli(&home).await,
        DaemonAction::QuarantineAgentWorktree { id, snapshot, yes } => {
            worktree_maintenance::quarantine_cli(&home, id, snapshot, yes).await
        }
        DaemonAction::CreateSession {
            workspace,
            profile,
            model,
            config,
            title,
        } => {
            session_store::create_session_cli(&home, workspace, profile, model, config, title).await
        }
        DaemonAction::Sessions => session_store::list_sessions_cli(&home).await,
        DaemonAction::Workspaces => workspace_store::list_cli(&home).await,
        DaemonAction::RegisterWorkspace {
            root,
            name,
            access,
            provider_profile,
            skills,
            mcp_servers,
        } => {
            workspace_store::register_cli(
                &home,
                root,
                name,
                access,
                provider_profile,
                skills,
                mcp_servers,
            )
            .await
        }
        DaemonAction::ActivateWorkspace { id } => workspace_store::activate_cli(&home, id).await,
        DaemonAction::RemoveWorkspace { id, yes } => {
            workspace_store::remove_cli(&home, id, yes).await
        }
        DaemonAction::Session { id } => session_store::show_session_cli(&home, id).await,
        DaemonAction::SearchSessions {
            query,
            workspace,
            status,
            profile,
            model,
            updated_after,
            updated_before,
        } => {
            session_store::search_sessions_cli(
                &home,
                query,
                workspace,
                status,
                profile,
                model,
                updated_after,
                updated_before,
            )
            .await
        }
        DaemonAction::RenameSession { id, title } => {
            session_store::rename_session_cli(&home, id, title).await
        }
        DaemonAction::ForkSession(args) => {
            session_store::fork_session_cli(&home, args.into()).await
        }
        DaemonAction::RewindSession {
            id,
            through_turn,
            restore_workspace,
        } => session_store::rewind_session_cli(&home, id, through_turn, restore_workspace).await,
        DaemonAction::ArchiveSession { id } => {
            session_store::archive_session_cli(&home, id, false).await
        }
        DaemonAction::UnarchiveSession { id } => {
            session_store::archive_session_cli(&home, id, true).await
        }
        DaemonAction::ExportSession { id, output } => {
            session_store::export_session_cli(&home, id, output).await
        }
        DaemonAction::DeleteSession { id, yes } => {
            session_store::delete_session_cli(&home, id, yes).await
        }
        DaemonAction::SubmitTurn {
            session_id,
            request_id,
            prompt,
        } => session_store::submit_turn_cli(&home, session_id, request_id, prompt).await,
        DaemonAction::Turns { session_id } => {
            session_store::list_turns_cli(&home, session_id).await
        }
        DaemonAction::Turn { id } => session_store::show_turn_cli(&home, id).await,
        DaemonAction::StopTurn { id } => session_store::stop_turn_cli(&home, id).await,
        DaemonAction::StopAgent { id } => {
            agent_control::control_agent(&home, id, agent_control::AgentCommandKind::Stop).await
        }
        DaemonAction::RetryAgent { id } => {
            agent_control::control_agent(&home, id, agent_control::AgentCommandKind::Retry).await
        }
        DaemonAction::InstructAgent { id, instruction } => {
            agent_control::instruct_agent(&home, id, instruction.join(" ")).await
        }
        DaemonAction::ContinueAgent { id, task } => {
            let receipt = continue_remote_agent(&home, id, task.join(" ")).await?;
            println!(
                "agent_continuation\tagent={}\trun={}\tturn={}",
                receipt.agent_id, receipt.run_id, receipt.turn_id
            );
            Ok(())
        }
        DaemonAction::DiffSnapshot { workspace } => {
            diff_review::snapshot_cli(&home, workspace).await
        }
        DaemonAction::DiffFile {
            workspace,
            snapshot,
            path,
            area,
        } => diff_review::content_cli(&home, workspace, snapshot, path, area).await,
        DaemonAction::DiffReview {
            workspace,
            snapshot,
            path,
            decision,
            note,
        } => diff_review::review_cli(&home, workspace, snapshot, path, decision, note).await,
        DaemonAction::DiffVerifications {
            workspace,
            snapshot,
        } => diff_review::verifications_cli(&home, workspace, snapshot).await,
        DaemonAction::DiffAttributions {
            workspace,
            snapshot,
        } => diff_review::attributions_cli(&home, workspace, snapshot).await,
        DaemonAction::DiffCommitPreview {
            workspace,
            snapshot,
            message,
            remote,
            tag,
        } => {
            diff_review::commit_preview_cli(&home, workspace, snapshot, message, remote, tag).await
        }
        DaemonAction::DiffRevert {
            workspace,
            snapshot,
            path,
            area,
        } => diff_review::revert_cli(&home, workspace, snapshot, path, area).await,
        DaemonAction::Cancel { id } => cancel_task(&home, id).await,
        DaemonAction::Pending => list_pending(&home).await,
        DaemonAction::Resolve { id, decision } => resolve_pending(&home, id, decision).await,
        DaemonAction::Answer { id, answer } => answer_pending(&home, id, answer).await,
        DaemonAction::Mobile { action } => mobile_cli(&home, action).await,
        DaemonAction::Run => run(&home).await,
        DaemonAction::BackgroundSupervisor => {
            unreachable!("background supervisor handled before loading Runtime home")
        }
    }
}

pub async fn attach(after: u64) -> Result<()> {
    let home = crate::config::willdeep_home()?;
    let paths = DaemonPaths::new(&home);
    let state = load_state(&paths.state).context("Runtime Daemon is not running")?;
    probe(&state)
        .await
        .context("Runtime Daemon is unavailable")?;
    println!(
        "Attached to WillDeep Runtime at {} after event {}. Ctrl+C detaches without stopping it.",
        state.address, after
    );
    let mut cursor = after;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("Detached at event {cursor}; Runtime continues running.");
                return Ok(());
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                for event in fetch_events(&state, cursor).await? {
                    println!("{}\t{}\t{}", event.sequence, event.kind, event.message);
                    cursor = cursor.max(event.sequence);
                }
            }
        }
    }
}

pub async fn detach() -> Result<()> {
    let home = crate::config::willdeep_home()?;
    let state =
        load_state(&DaemonPaths::new(&home).state).context("Runtime Daemon is not running")?;
    let health = probe(&state)
        .await
        .context("Runtime Daemon is unavailable")?;
    println!(
        "Client detached; Runtime pid {} continues running (uptime {}s).",
        health.pid, health.uptime_seconds
    );
    Ok(())
}

pub async fn api(
    operation: String,
    params_file: Option<PathBuf>,
    request_id: Option<uuid::Uuid>,
    ndjson: bool,
) -> Result<()> {
    if !willdeep_runtime_protocol::SUPPORTED_OPERATIONS.contains(&operation.as_str())
        && !matches!(operation.as_str(), "agent.prompt" | "agent.wait")
    {
        bail!("unknown Runtime operation: {operation}");
    }
    let params = match params_file.as_deref() {
        None => serde_json::json!({}),
        Some(path) if path == Path::new("-") => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            serde_json::from_str(&input).context("parse API params from stdin")?
        }
        Some(path) => serde_json::from_slice(&std::fs::read(path)?)
            .with_context(|| format!("parse API params file as JSON: {}", path.display()))?,
    };
    if !params.is_object() {
        bail!("API params must be a JSON object");
    }
    let home = crate::config::willdeep_home()?;
    let state = state_for_operation(&home, &operation, &params).await?;
    if operation == "event.stream" {
        if !ndjson {
            bail!("event.stream is an NDJSON stream; pass --ndjson");
        }
        return stream_api_events(
            &state,
            &params,
            request_id.unwrap_or_else(uuid::Uuid::new_v4),
        )
        .await;
    }
    let response: willdeep_runtime_protocol::ApiResponse<serde_json::Value> =
        runtime_client(&state)?
            .call(operation, &params, request_id)
            .await?;
    let failed = matches!(
        response,
        willdeep_runtime_protocol::ApiResponse::Error { .. }
    );
    let value = serde_json::to_value(response)?;
    if ndjson {
        println!("{}", serde_json::to_string(&value)?);
    } else {
        println!("{}", serde_json::to_string_pretty(&value)?);
    }
    if failed {
        bail!("Runtime API operation failed; inspect the error envelope above");
    }
    Ok(())
}

async fn stream_api_events(
    state: &DaemonState,
    params: &serde_json::Value,
    request_id: uuid::Uuid,
) -> Result<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StreamParams {
        #[serde(default)]
        after: u64,
        #[serde(default = "default_event_limit")]
        limit: usize,
    }

    let params: StreamParams = serde_json::from_value(params.clone())
        .context("event.stream params must contain only after and limit")?;
    let mut events = runtime_client(state)?
        .stream_events(params.after, params.limit, Some(request_id))
        .await?;
    let mut stdout = std::io::stdout().lock();
    while let Some(event) = events.next::<RuntimeEvent>().await? {
        serde_json::to_writer(&mut stdout, &event)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
    }
    Ok(())
}

async fn submit(
    home: &Path,
    workspace: Option<PathBuf>,
    profile: Option<String>,
    model: Option<String>,
    config: Option<PathBuf>,
    prompt: Vec<String>,
) -> Result<()> {
    let prompt = prompt.join(" ");
    let workspace = workspace_store::resolve_cli_root(home, workspace).await?;
    let task = submit_runtime_prompt(
        home,
        &RuntimeSubmitOptions {
            workspace,
            profile,
            model,
            config,
        },
        prompt,
        Vec::new(),
    )
    .await?;
    println!(
        "submitted\tid={}\tstatus={:?}\tworkspace={}",
        task.id,
        task.status,
        task.workspace.display()
    );
    Ok(())
}

pub(crate) async fn submit_runtime_prompt(
    home: &Path,
    options: &RuntimeSubmitOptions,
    prompt: String,
    attachments: Vec<willdeep_core::MessageAttachment>,
) -> Result<RuntimeTask> {
    if prompt.trim().is_empty() && attachments.is_empty() {
        bail!("Runtime task prompt and attachments must not both be empty");
    }
    let state = ensure_running(home).await?;
    Ok(
        internal_transport::InternalRuntimeClient::from_state(&state)?
            .post(
                "/v1/internal/tasks",
                &SubmitTask {
                    execution_session_id: None,
                    team_control: None,
                    prompt,
                    attachments,
                    workspace: options.workspace.canonicalize()?,
                    workspace_access: None,
                    approval_handle: None,
                    instruction_inbox: None,
                    workspace_skills: None,
                    workspace_mcp_servers: None,
                    profile: options.profile.clone(),
                    model: options.model.clone(),
                    reasoning_level: None,
                    config: options.config.clone(),
                    session_id: None,
                    turn_id: None,
                    origin_client: Some(crate::client_identity(crate::Surface::Cli).to_owned()),
                    replay_existing_user_message: false,
                },
            )
            .await?,
    )
}

async fn list_tasks(home: &Path) -> Result<()> {
    let state = require_running(home).await?;
    for task in runtime_client(&state)?.tasks().await?.into_result()? {
        print_public_task(&task);
    }
    Ok(())
}

async fn show_task(home: &Path, id: uuid::Uuid) -> Result<()> {
    let state = require_running(home).await?;
    let task = runtime_client(&state)?.task(id).await?.into_result()?;
    print_public_task(&task);
    Ok(())
}

async fn list_agents(home: &Path) -> Result<()> {
    let state = require_running(home).await?;
    for agent in runtime_client(&state)?.agents().await?.into_result()? {
        print_public_agent(&agent);
    }
    Ok(())
}

async fn show_agent(home: &Path, id: uuid::Uuid) -> Result<()> {
    let state = require_running(home).await?;
    let agent = runtime_client(&state)?.agent(id).await?.into_result()?;
    print_public_agent(&agent);
    println!(
        "policy\tmax_turns={}\ttoken_budget={}\ttimeout_seconds={}",
        agent
            .max_turns
            .map_or_else(|| "-".to_owned(), |value| value.to_string()),
        agent
            .token_budget
            .map_or_else(|| "-".to_owned(), |value| value.to_string()),
        agent
            .timeout_seconds
            .map_or_else(|| "-".to_owned(), |value| value.to_string())
    );
    println!(
        "citations\tchecked={}\tunverifiable={}",
        agent
            .claims_checked
            .map_or_else(|| "-".to_owned(), |value| value.to_string()),
        agent
            .claims_unverifiable
            .map_or_else(|| "-".to_owned(), |value| value.to_string())
    );
    println!(
        "verdict\tverified={}\tattempts={}\tcommit={}",
        match agent.verifier_passed {
            Some(true) => "passed",
            Some(false) => "failed",
            None => "not-verified",
        },
        agent
            .attempts
            .map_or_else(|| "-".to_owned(), |value| value.to_string()),
        agent.repo_commit.as_deref().unwrap_or("-")
    );
    if let Some(report) = &agent.report {
        println!("report\n{report}");
    }
    Ok(())
}

/// Delegation and model-tier numbers computed from the agent records the
/// Runtime still holds — no separate counters to drift out of sync with
/// reality. The arithmetic lives in [`crate::agent_metrics`] so the text
/// report, `--json` and the publish script cannot disagree.
async fn report_agent_metrics(home: &Path, json: bool, since: Option<&str>) -> Result<()> {
    let since = since
        .map(|window| crate::agent_metrics::parse_since(window, now()))
        .transpose()?;
    let state = require_running(home).await?;
    let agents = runtime_client(&state)?.agents().await?.into_result()?;
    let metrics = crate::agent_metrics::AgentMetrics::compute(&agents, since);
    if json {
        println!("{}", serde_json::to_string_pretty(&metrics)?);
    } else {
        print!("{}", metrics.render_text());
    }
    Ok(())
}

async fn cancel_task(home: &Path, id: uuid::Uuid) -> Result<()> {
    let state = ensure_running(home).await?;
    let task = runtime_client(&state)?
        .cancel_task(id, uuid::Uuid::new_v4())
        .await?
        .into_result()?;
    print_public_task(&task);
    Ok(())
}

/// Observe an existing Runtime without acquiring a lease, cleaning stale files,
/// migrating stores, or starting a replacement process.
async fn require_running(home: &Path) -> Result<DaemonState> {
    let state = load_state(&DaemonPaths::new(home).state).context(
        "Runtime is not running or its state is unreadable; query did not start it. Use `willdeep daemon start` explicitly if needed",
    )?;
    probe(&state)
        .await
        .context("Runtime is unavailable or its state is stale; query left its state unchanged")?;
    Ok(state)
}

pub(crate) async fn desktop_capabilities(
    home: &Path,
    start: bool,
) -> Result<willdeep_runtime_protocol::RuntimeCapabilities> {
    let state = if start {
        ensure_running(home).await?
    } else {
        require_running(home).await?
    };
    Ok(runtime_client(&state)?
        .capabilities(None)
        .await?
        .into_result()?)
}

async fn state_for_operation(
    home: &Path,
    operation: &str,
    params: &serde_json::Value,
) -> Result<DaemonState> {
    // Cleanup previews share an operation name with deletion. Mobile/Web
    // settings are mutations even though their handlers bypass idempotency.
    let cleanup_preview = operation == "schedule.cleanup" && params["preview"] == true;
    let mutating = control_api::is_mutating_operation(operation)
        || matches!(
            operation,
            "mobile.enable" | "mobile.disable" | "webapp.start" | "webapp.stop"
        );
    if mutating && !cleanup_preview {
        ensure_running(home).await
    } else {
        require_running(home).await
    }
}

async fn ensure_running(home: &Path) -> Result<DaemonState> {
    let path = DaemonPaths::new(home).state;
    if let Ok(state) = load_state(&path)
        && probe(&state).await.is_ok()
    {
        return Ok(state);
    }
    // 单测进程的 current_exe() 是测试 harness，不是 willdeep 主程序。把它当
    // daemon 拉起时，`daemon run` 会被 libtest 当成过滤器再次执行测试；而
    // daemon start 又会脱离进程组，测试结束时甚至 TaskStop 都收不到它。
    #[cfg(test)]
    anyhow::bail!("unit tests must not start a Runtime Daemon from the test harness binary");
    #[cfg(not(test))]
    {
        start(home, false, &print_progress).await?;
        load_state(&path)
    }
}

fn print_public_task(task: &willdeep_runtime_protocol::RuntimeTask) {
    println!(
        "{}\t{:?}\texit={}\t{}",
        task.id,
        task.status,
        task.exit_code
            .map_or_else(|| "-".to_owned(), |code| code.to_string()),
        task.workspace.as_deref().unwrap_or("-")
    );
}

fn print_public_agent(agent: &willdeep_runtime_protocol::RuntimeAgent) {
    println!(
        "{}\t{:?}\ttask={}\tparent={}\tprofile={}\tlabel={}\tmode={}\tturn={}/{}\ttool={}\ttokens={}/{}\ttimeout={}\t{}",
        agent.id,
        agent.status,
        agent.task_id,
        agent
            .parent_id
            .map_or_else(|| "-".to_owned(), |id| id.to_string()),
        agent.profile.as_deref().unwrap_or("-"),
        agent.label.as_deref().unwrap_or("-"),
        if agent.background {
            "background"
        } else {
            "foreground"
        },
        agent.current_turn,
        agent
            .max_turns
            .map_or_else(|| "-".to_owned(), |value| value.to_string()),
        agent.current_tool.as_deref().unwrap_or("-"),
        agent
            .total_tokens
            .map_or_else(|| "-".to_owned(), |tokens| tokens.to_string()),
        agent
            .token_budget
            .map_or_else(|| "-".to_owned(), |value| value.to_string()),
        agent
            .timeout_seconds
            .map_or_else(|| "-".to_owned(), |value| value.to_string()),
        agent.workspace.as_deref().unwrap_or("-")
    );
}

async fn list_pending(home: &Path) -> Result<()> {
    let state = require_running(home).await?;
    let client = runtime_client(&state)?;
    for approval in client.approvals().await?.into_result()? {
        println!(
            "{}\tapproval\ttask={}\t{}",
            approval.id, approval.task_id, approval.description
        );
    }
    for question in client.questions().await?.into_result()? {
        println!(
            "{}\tquestion\ttask={}\t{}",
            question.id, question.task_id, question.question
        );
    }
    Ok(())
}

async fn resolve_pending(home: &Path, id: uuid::Uuid, decision: ApprovalArg) -> Result<()> {
    let decision = match decision {
        ApprovalArg::AllowOnce => willdeep_runtime_protocol::ApprovalDecision::AllowOnce,
        ApprovalArg::AllowTask => willdeep_runtime_protocol::ApprovalDecision::AllowTask,
        ApprovalArg::Deny => willdeep_runtime_protocol::ApprovalDecision::Deny,
        ApprovalArg::AlwaysAllow => willdeep_runtime_protocol::ApprovalDecision::AlwaysAllow,
    };
    let state = ensure_running(home).await?;
    let result = runtime_client(&state)?
        .resolve_approval(
            &willdeep_runtime_protocol::ResolveApprovalParams { id, decision },
            uuid::Uuid::new_v4(),
        )
        .await?
        .into_result()?;
    print_interaction_result(&result);
    Ok(())
}

async fn answer_pending(home: &Path, id: uuid::Uuid, answer: Vec<String>) -> Result<()> {
    let answer = answer.join(" ");
    if answer.trim().is_empty() {
        bail!("answer must not be empty");
    }
    let state = ensure_running(home).await?;
    let result = runtime_client(&state)?
        .answer_question(
            &willdeep_runtime_protocol::AnswerQuestionParams {
                id,
                answer: Some(answer),
            },
            uuid::Uuid::new_v4(),
        )
        .await?
        .into_result()?;
    print_interaction_result(&result);
    Ok(())
}

fn print_interaction_result(result: &willdeep_runtime_protocol::RuntimeInteractionResult) {
    println!(
        "resolved\tid={}\ttask={}\tstatus={:?}",
        result.id, result.task_id, result.status
    );
}

struct RuntimeApprover {
    client: internal_transport::InternalRuntimeClient,
    task_id: uuid::Uuid,
}

pub fn runtime_approver(
    connection: Option<&RuntimeConnection>,
) -> Result<Option<Arc<dyn willdeep_core::Approver>>> {
    let Some(connection) = connection else {
        return Ok(None);
    };
    Ok(Some(Arc::new(RuntimeApprover {
        client: internal_transport::InternalRuntimeClient::new(
            connection.url.clone(),
            connection.token.clone(),
        )?,
        task_id: connection.task_id,
    })))
}

impl RuntimeApprover {
    async fn interact(&self, kind: InteractionKind) -> Result<InteractionResolution> {
        Ok(self
            .client
            .post(
                &format!("/v1/internal/tasks/{}/interactions", self.task_id),
                &CreateInteraction {
                    kind,
                    action_id: willdeep_core::tools::current_action_id(),
                },
            )
            .await?)
    }
}

mod runtime_approver;

/// Progress sink for daemon lifecycle work. The CLI prints; the TUI routes
/// lines into the transcript, where a stray `println!` would corrupt the
/// screen.
pub(crate) type DaemonProgress<'a> = &'a (dyn Fn(String) + Send + Sync);

fn print_progress(line: String) {
    println!("{line}");
}

/// TUI-facing wrappers. They perform exactly the same work as the CLI
/// subcommands — same drain, same handoff — and return the message instead
/// of writing to stdout.
pub(crate) async fn runtime_status_message(home: &Path) -> Result<String> {
    status(home).await
}

pub(crate) async fn runtime_start(home: &Path, report: DaemonProgress<'_>) -> Result<String> {
    start(home, true, report).await?;
    status(home).await
}

pub(crate) async fn runtime_stop(home: &Path) -> Result<String> {
    stop(home).await
}

/// Runtime 里还没终结的任务数（含等人审批、等人回答的）。自动升级只在它为 0 时
/// 进行：交接会把等人的任务一起丢掉，而它们可能在别的工作区、用户此刻看不到。
pub(crate) async fn runtime_unfinished_task_count(home: &Path) -> Result<usize> {
    use willdeep_runtime_protocol::TaskStatus;
    let state = load_state(&DaemonPaths::new(home).state)?;
    let tasks = runtime_client(&state)?
        .tasks()
        .await
        .context("list Runtime tasks")?
        .into_result()
        .map_err(|error| anyhow::anyhow!("list Runtime tasks: {error:?}"))?;
    Ok(tasks
        .iter()
        .filter(|task| {
            !matches!(
                task.status,
                TaskStatus::Completed
                    | TaskStatus::Partial
                    | TaskStatus::Failed
                    | TaskStatus::Cancelled
                    | TaskStatus::Interrupted
            )
        })
        .count())
}

pub(crate) async fn runtime_upgrade(
    home: &Path,
    timeout_seconds: u64,
    language: crate::i18n::Language,
    report: DaemonProgress<'_>,
) -> Result<String> {
    upgrade(
        home,
        timeout_seconds,
        HandoffMode::Upgrade { force: false },
        language,
        report,
    )
    .await
}

pub(crate) async fn runtime_restart(
    home: &Path,
    timeout_seconds: u64,
    language: crate::i18n::Language,
    report: DaemonProgress<'_>,
) -> Result<String> {
    upgrade(
        home,
        timeout_seconds,
        HandoffMode::Restart,
        language,
        report,
    )
    .await
}

/// 单测进程的 `current_exe()` 是测试 harness。把它拉起成 daemon 后，libtest
/// 会把隐藏参数当过滤器再次执行测试，而且 `process_group(0)` 让子进程逃过
/// 测试结束时的进程组清理。所有 daemon 启动路径统一在这里拦住。
#[cfg(test)]
fn allow_daemon_start() -> Result<()> {
    anyhow::bail!("unit tests must not start a Runtime Daemon from the test harness binary")
}

#[cfg(not(test))]
fn allow_daemon_start() -> Result<()> {
    Ok(())
}

async fn start(home: &Path, announce: bool, report: DaemonProgress<'_>) -> Result<()> {
    allow_daemon_start()?;
    let paths = DaemonPaths::new(home);
    std::fs::create_dir_all(&paths.directory)?;
    if let Ok(state) = load_state(&paths.state)
        && probe(&state).await.is_ok()
    {
        if announce {
            report(format!(
                "WillDeep Runtime Daemon is already running (pid {}).",
                state.pid
            ));
        }
        return Ok(());
    }
    let lock = match acquire_daemon_lock(&paths.lock) {
        Ok(lock) => lock,
        Err(mut error) => {
            let mut recovered_lock = None;
            for _ in 0..LOCK_RECOVERY_ATTEMPTS {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if let Ok(state) = load_state(&paths.state)
                    && probe(&state).await.is_ok()
                {
                    if announce {
                        report(format!(
                            "WillDeep Runtime Daemon is already running (pid {}).",
                            state.pid
                        ));
                    }
                    return Ok(());
                }
                match acquire_daemon_lock(&paths.lock) {
                    Ok(lock) => {
                        recovered_lock = Some(lock);
                        break;
                    }
                    Err(next_error) => error = next_error,
                }
            }
            recovered_lock
                .ok_or(error)
                .context("another Runtime Daemon owns a live lease or did not finish starting")?
        }
    };
    remove_stale_state(&paths.state)?;
    let mut lock_cleanup = OwnedLockCleanup::new(paths.lock.clone(), lock.token.clone());
    let stdout = append_log(&paths.log)?;
    let stderr = stdout.try_clone()?;
    let executable = std::env::current_exe().context("resolve current WillDeep executable")?;
    let mut command = Command::new(executable);
    command
        .args(["daemon", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .env("WILLDEEP_DAEMON_LOCK_TOKEN", &lock.token);
    detached_spawn::configure_detached(&mut command)?;
    let child = command.spawn().context("start Runtime Daemon")?;

    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Ok(state) = load_state(&paths.state)
            && probe(&state).await.is_ok()
        {
            if announce {
                report(format!(
                    "WillDeep Runtime Daemon started (pid {}, {}).",
                    state.pid, state.address
                ));
            }
            lock_cleanup.disarm();
            return Ok(());
        }
    }
    bail!(
        "Runtime Daemon process {} did not become healthy; inspect {}",
        child.id(),
        paths.log.display()
    )
}

async fn status(home: &Path) -> Result<String> {
    let paths = DaemonPaths::new(home);
    let state = match load_state(&paths.state) {
        Ok(state) => state,
        Err(_) => {
            return Ok("WillDeep Runtime Daemon is stopped.".to_owned());
        }
    };
    match probe(&state).await {
        Ok(health) => {
            let display_status = if health.status == "draining" {
                "draining"
            } else {
                "running"
            };
            Ok(format!(
                "{}\tpid={}\taddress={}\tversion={}\tuptime={}s",
                display_status, state.pid, state.address, health.version, health.uptime_seconds
            ))
        }
        Err(error) => bail!("Runtime Daemon state is stale (pid {}): {error}", state.pid),
    }
}

async fn capabilities_cli(home: &Path) -> Result<()> {
    let state = require_running(home).await?;
    let response = runtime_client(&state)?.capabilities(None).await?;
    println!("{}", serde_json::to_string_pretty(&response)?);
    Ok(())
}

fn runtime_client(state: &DaemonState) -> Result<willdeep_runtime_client::RuntimeClient> {
    #[cfg(unix)]
    if let Some(LocalTransportState::UnixSocket { path }) = &state.local_transport {
        return Ok(willdeep_runtime_client::RuntimeClient::new_unix_socket(
            path,
            state.token.clone(),
        )?);
    }
    #[cfg(windows)]
    if let Some(LocalTransportState::WindowsNamedPipe { name }) = &state.local_transport {
        return Ok(
            willdeep_runtime_client::RuntimeClient::new_windows_named_pipe(
                name,
                state.token.clone(),
            )?,
        );
    }
    Ok(willdeep_runtime_client::RuntimeClient::new(
        format!("http://{}", state.address),
        state.token.clone(),
    )?)
}

async fn stop(home: &Path) -> Result<String> {
    let paths = DaemonPaths::new(home);
    let state = match load_state(&paths.state) {
        Ok(state) => state,
        Err(_) => {
            return Ok("WillDeep Runtime Daemon is already stopped.".to_owned());
        }
    };
    match internal_transport::InternalRuntimeClient::from_state(&state)?
        .post_empty("/v1/internal/shutdown")
        .await
    {
        Ok(()) => {}
        Err(error) if error.status_code() == Some(404) => runtime_client(&state)?
            .post_empty("/v1/shutdown")
            .await
            .context("contact pre-internal-transport Runtime Daemon")?,
        Err(error) => return Err(error).context("contact Runtime Daemon"),
    }
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if !paths.state.exists() {
            return Ok("WillDeep Runtime Daemon stopped.".to_owned());
        }
    }
    bail!("Runtime Daemon acknowledged shutdown but did not exit")
}

#[derive(Clone, Copy)]
enum HandoffMode {
    Upgrade { force: bool },
    Restart,
}

async fn upgrade(
    home: &Path,
    timeout_seconds: u64,
    mode: HandoffMode,
    language: crate::i18n::Language,
    report: DaemonProgress<'_>,
) -> Result<String> {
    let paths = DaemonPaths::new(home);
    let state = match load_state(&paths.state) {
        Ok(state) => state,
        Err(_) => {
            start(home, true, report).await?;
            return status(home).await;
        }
    };
    let health = probe(&state).await.context("contact Runtime Daemon")?;
    match mode {
        HandoffMode::Upgrade { force: false } if health.version == willdeep_core::VERSION => {
            return Ok(format!(
                "WillDeep Runtime Daemon already runs version {} (pid {}).",
                health.version, state.pid
            ));
        }
        HandoffMode::Restart if health.version != willdeep_core::VERSION => bail!(
            "Runtime is version {}, but this client is {}. Use a matching client to restart it, or use `willdeep daemon upgrade` to replace it intentionally.",
            health.version,
            willdeep_core::VERSION
        ),
        _ => {}
    }
    // Waiting tasks cannot survive a Runtime process restart: their futures
    // live in the old process. Refuse handoff while any human gate is pending,
    // so an ask_user prompt remains answerable in the current Runtime.
    let client = runtime_client(&state)?;
    if upgrade_diagnostics::report_waiting_tasks(&client, language, report).await {
        bail!(upgrade_diagnostics::blocked_hint(language, mode));
    }
    let internal_drain = internal_transport::InternalRuntimeClient::from_state(&state)?
        .post_empty("/v1/internal/drain")
        .await;
    match internal_drain {
        Ok(()) => {}
        Err(error) if error.status_code() == Some(404) => {
            match runtime_client(&state)?.post_empty("/v1/drain").await {
                Ok(()) => {}
                Err(willdeep_runtime_client::ClientError::HttpStatus(404)) => {
                    bail!(
                        "Runtime {} predates safe drain handoff; no task was stopped. Finish active work, run `willdeep daemon stop`, then start this version once",
                        health.version
                    );
                }
                Err(error) => return Err(error).context("request legacy Runtime Daemon drain"),
            }
        }
        Err(error) if error.status_code() == Some(409) => {
            upgrade_diagnostics::report_waiting_tasks(&client, language, report).await;
            bail!(upgrade_diagnostics::blocked_hint(language, mode));
        }
        Err(error) => return Err(error).context("request Runtime Daemon drain"),
    }
    report(format!(
        "Draining Runtime {} (pid {}); active work will continue before handoff.",
        health.version, state.pid
    ));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_seconds);
    let mut replacement = None;
    loop {
        if let Ok(current) = load_state(&paths.state)
            && current.token == state.token
            && let Ok(health) = probe(&current).await
            && health.status != "draining"
        {
            upgrade_diagnostics::report_waiting_tasks(&client, language, report).await;
            bail!(upgrade_diagnostics::blocked_hint(language, mode));
        }
        match load_state(&paths.state) {
            Ok(candidate) if candidate.token != state.token => {
                if probe(&candidate).await.is_ok() {
                    replacement = Some(candidate);
                    break;
                }
            }
            Err(_) => break,
            _ => {}
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "Runtime is still draining after {}s; it will stop after active work finishes. Run `willdeep daemon start` afterward",
                timeout_seconds
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let replacement = match replacement {
        Some(replacement) => replacement,
        None => {
            start(home, false, report).await?;
            load_state(&paths.state)?
        }
    };
    let replacement_health = probe(&replacement).await?;
    Ok(match mode {
        HandoffMode::Restart if replacement_health.version == health.version => format!(
            "WillDeep Runtime restarted: pid {} -> {} (version {}).",
            state.pid, replacement.pid, replacement_health.version
        ),
        _ => format!(
            "WillDeep Runtime handoff complete: {} -> {} (pid {}).",
            health.version, replacement_health.version, replacement.pid
        ),
    })
}

async fn logs(home: &Path, lines: usize, follow: bool) -> Result<()> {
    let path = DaemonPaths::new(home).log;
    let mut file = File::open(&path)
        .with_context(|| format!("open Runtime Daemon log at {}", path.display()))?;
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    let tail = content
        .lines()
        .rev()
        .take(lines.max(1))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    if !tail.is_empty() {
        println!("{tail}");
    }
    if !follow {
        return Ok(());
    }
    let mut position = file.seek(SeekFrom::End(0))?;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = tokio::time::sleep(Duration::from_millis(250)) => {
                let length = file.metadata()?.len();
                if length < position {
                    position = 0;
                }
                if length > position {
                    file.seek(SeekFrom::Start(position))?;
                    let mut chunk = String::new();
                    file.read_to_string(&mut chunk)?;
                    print!("{chunk}");
                    position = length;
                }
            }
        }
    }
}

async fn run(home: &Path) -> Result<()> {
    let paths = DaemonPaths::new(home);
    std::fs::create_dir_all(&paths.directory)?;
    let lock_token = std::env::var("WILLDEEP_DAEMON_LOCK_TOKEN")
        .context("daemon run is an internal command requiring an acquired lock")?;
    let lock = load_daemon_lock(&paths.lock)?;
    if lock.token != lock_token {
        bail!("Runtime Daemon lock ownership changed before startup");
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind Runtime Daemon control endpoint")?;
    let address = listener.local_addr()?;
    let started_at = now();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let (local_listener, local_transport, local_endpoint) =
        local_transport::bind(&paths.local_socket, &token)?;
    let state = DaemonState {
        schema: STATE_SCHEMA,
        version: willdeep_core::VERSION.to_owned(),
        pid: std::process::id(),
        address,
        token,
        started_at,
        local_transport: Some(local_transport),
    };
    write_state(&paths.state, &state)?;
    let cleanup = StateCleanup {
        path: paths.state.clone(),
        token: state.token.clone(),
        lock_path: paths.lock.clone(),
        lock_token,
        local_endpoint: Some(local_endpoint),
    };
    let lock_heartbeat = spawn_lock_heartbeat(paths.lock.clone(), cleanup.lock_token.clone());
    let result = run_daemon_services(home, &paths, state, listener, local_listener).await;
    finish_daemon_run(result, lock_heartbeat, cleanup).await?;
    eprintln!("WillDeep Runtime Daemon stopped");
    Ok(())
}

async fn run_daemon_services(
    home: &Path,
    paths: &DaemonPaths,
    state: DaemonState,
    listener: tokio::net::TcpListener,
    local_listener: local_transport::LocalListener,
) -> Result<()> {
    let address = state.address;
    let started_at = state.started_at;
    let (shutdown_signal, shutdown_receiver) = watch::channel(false);
    // 接任务之前把旧 Runtime 的用量补进账本（仅一次，有标记即跳过；失败只警告）。
    let backfill_home = home.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        crate::usage_cmd::backfill_on_daemon_start(&backfill_home)
    })
    .await;
    let event_log_settings = crate::config::event_log_settings_from_config(
        &crate::config::LoadedConfig::load_runtime(None),
    );
    let events = Arc::new(EventLog::open(
        paths.events.clone(),
        home,
        &event_log_settings,
    )?);
    let agents = Arc::new(AgentStore::open(paths.agents.clone())?);
    let agent_commands = Arc::new(AgentCommandStore::open(paths.agent_commands.clone())?);
    let sessions = Arc::new(session_store::RuntimeSessionStore::open_guarded(
        paths.runtime_sessions.clone(),
        home,
        &paths.tools,
    )?);
    // 反馈账本（RSI 强反馈）：所有前端的轮次都从这里过，一处挂上即全覆盖。
    // 配置读不出来就按默认（开、只记 hash），不为它挡启动。
    let feedback_settings = crate::config::LoadedConfig::load_runtime(None)
        .map(|loaded| loaded.file.feedback)
        .unwrap_or_default();
    if feedback_settings.enabled {
        let dir = willdeep_core::feedback::feedback_dir(home);
        sessions.set_feedback(
            willdeep_core::feedback::FeedbackRecorder::new(
                willdeep_core::feedback::shared_sink(&dir),
                "unknown",
                feedback_settings.store_text,
            )
            // 追问、纠正、中断都是对主 Agent 输出的反应。
            .with_prompt_bundle(willdeep_core::prompt_bundle::main_bundle()),
        );
        let retain_months = feedback_settings.retain_months;
        let _ = tokio::task::spawn_blocking(move || {
            willdeep_core::feedback::prune(&dir, retain_months)
        })
        .await;
    }
    let (turn_scheduler, mut scheduled_sessions) = tokio::sync::mpsc::unbounded_channel();
    let work_gate = Arc::new(RwLock::new(false));
    let tasks = Arc::new(TaskManager::open(TaskManagerOptions {
        path: paths.tasks.clone(),
        interactions_path: paths.interactions.clone(),
        home: home.to_path_buf(),
        events: events.clone(),
        agents: agents.clone(),
        sessions: sessions.clone(),
        turn_scheduler,
        runtime_url: format!("http://{address}"),
        runtime_token: state.token.clone(),
    })?);
    report_execution_resource_recovery(&events, &agents, &agent_commands, &tasks.tools)?;
    tasks.report_herdr_state().await;
    let server_state = Arc::new(ServerState {
        home: home.to_path_buf(),
        token: state.token.clone(),
        started_at,
        shutdown: shutdown_signal.clone(),
        events: events.clone(),
        tasks: tasks.clone(),
        agents: agents.clone(),
        agent_commands: agent_commands.clone(),
        sessions: sessions.clone(),
        workspaces: tasks.workspaces.clone(),
        diff_review_lock: Arc::new(tokio::sync::Mutex::new(())),
        idempotency: Arc::new(control_api::IdempotencyStore::open(
            paths.idempotency.clone(),
        )?),
        local_transport: state.local_transport.clone(),
        tools: tasks.tools.clone(),
        work_gate: work_gate.clone(),
        connections: idle_exit::connection_counter(),
        kernel_store: willdeep_core::kernel_store::KernelStore::new(home),
        mobile: Arc::new(mobile_gateway::MobileRelay::new(home)),
        web_app: Arc::new(web_app::WebAppService::new(home)),
        intake: Arc::new(intake::IntakeService::new(home)),
    });
    crate::automations::skills::ensure_builtin_skills(home);
    crate::automations::recover(home)?;
    server_state.mobile.bind(&server_state);
    // Web 页保存入口配置后要按新配置重开监听，把同一份句柄交过去。
    server_state
        .web_app
        .attach_intake(Arc::clone(&server_state.intake));
    // 上次开着手机中继就接着连：关掉终端、升级 Runtime 都不该让手机掉线。
    server_state.mobile.resume();
    server_state.web_app.resume(shutdown_signal.subscribe());
    // 公网入口与 Web 是两个监听：站点、表单和 webhook 走这里，不碰管理面。
    server_state
        .intake
        .apply(&crate::config::default_config_path().unwrap_or_else(|_| home.join("config.toml")))
        .await;
    server_state
        .intake
        .watch_shutdown(shutdown_signal.subscribe());
    // 没人用就自己退。评测和一次性运行拉起的 daemon 脱离了调用方的进程组，
    // 调用方既杀不掉也删不掉它的目录；这里是唯一不依赖调用方的退路。
    idle_exit::spawn(server_state.clone());
    // 定时任务（willdeep-scheduler 内置插件）：插件启用时按点开新会话。
    child_sessions::spawn(server_state.clone());
    scheduler::spawn(server_state.clone());
    screenplay::recover(home);
    deferred_gates::spawn(server_state.clone());
    production::recover(home);
    let scheduler_state = server_state.clone();
    let retrying_sessions = Arc::new(Mutex::new(HashSet::new()));
    let claim_failures = Arc::new(Mutex::new(HashMap::<uuid::Uuid, u32>::new()));
    tokio::spawn(async move {
        while let Some(first) = scheduled_sessions.recv().await {
            for session_id in turn_scheduler::ready_batch(first, &mut scheduled_sessions) {
                let work_guard = scheduler_state.work_gate.read().await;
                if *work_guard {
                    continue;
                }
                let claimed = match scheduler_state.sessions.claim_next(session_id) {
                    Ok(claimed) => {
                        if let Ok(mut failures) = claim_failures.lock() {
                            failures.remove(&session_id);
                        }
                        claimed
                    }
                    Err(error) => {
                        eprintln!(
                            "claim queued Runtime Turn for Session {session_id}: {}",
                            willdeep_core::judge::redact_credentials(&format!("{error:#}"))
                        );
                        let retry_scheduled = retrying_sessions
                            .lock()
                            .is_ok_and(|mut retrying| retrying.insert(session_id));
                        if retry_scheduled {
                            let attempt = claim_failures
                                .lock()
                                .map(|mut failures| {
                                    let attempt = failures.entry(session_id).or_default();
                                    *attempt = attempt.saturating_add(1);
                                    *attempt
                                })
                                .unwrap_or(1);
                            let exponent = attempt.saturating_sub(1).min(7);
                            let delay_ms = 250_u64.saturating_mul(1_u64 << exponent).min(30_000);
                            let retry_tasks = scheduler_state.tasks.clone();
                            let retrying_sessions = retrying_sessions.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                                if let Ok(mut retrying) = retrying_sessions.lock() {
                                    retrying.remove(&session_id);
                                }
                                if let Err(error) = retry_tasks.schedule_session(session_id) {
                                    eprintln!(
                                        "retry scheduling Runtime Turn for Session {session_id}: {}",
                                        willdeep_core::judge::redact_credentials(&format!(
                                            "{error:#}"
                                        ))
                                    );
                                }
                            });
                        }
                        continue;
                    }
                };
                let Some(mut claimed) = claimed else {
                    continue;
                };
                // A queued child owns no worktree. Only after the execution slot is
                // admitted do we create or re-adopt its dedicated checkout.
                if let Err(error) =
                    child_sessions::ensure_for_claim(&scheduler_state, &mut claimed.request).await
                {
                    let _ = scheduler_state.sessions.complete_claim_failure(
                        claimed.metadata.id,
                        format!("prepare child worktree: {error:#}"),
                    );
                    let _ = scheduler_state.tasks.schedule_session(session_id);
                    continue;
                }
                let turn_id = claimed.metadata.id;
                match scheduler_state.tasks.submit(claimed.request).await {
                    Ok(task) => {
                        if task.status == RuntimeTaskStatus::Cancelled {
                            let _ = scheduler_state.tasks.schedule_session(session_id);
                            continue;
                        }
                        let _ = scheduler_state.events.append(
                            "turn.started",
                            format!(
                                "session_id={session_id} turn_id={turn_id} task_id={}",
                                task.id
                            ),
                        );
                    }
                    Err(error) => {
                        let _ = scheduler_state.sessions.complete_claim_failure(
                            turn_id,
                            format!("start queued Turn task: {error:#}"),
                        );
                        let _ = scheduler_state.tasks.schedule_session(session_id);
                    }
                }
                drop(work_guard);
            }
        }
    });
    // 重启打断了还在进行的目标：各排一轮续推（RA4）。排进去的轮次由下面的
    // 调度或 `goal_resume` 自己叫醒调度通道领走。
    goal_resume::spawn(
        server_state.clone(),
        crate::config::LoadedConfig::load_runtime(None)
            .map(|loaded| loaded.file.agent)
            .unwrap_or_default(),
    );
    for session_id in sessions.schedulable_sessions()? {
        tasks.schedule_session(session_id)?;
    }
    let intake_service = Arc::clone(&server_state.intake);
    let app = Router::new()
        .route("/v1/health", get(health))
        .route("/v1/capabilities", get(capabilities_handler))
        .route("/v1/api", control_api::route())
        .route("/v1/events", get(events_handler))
        .route(
            "/v1/events/stream",
            get(event_stream::events_stream_handler),
        )
        .route(
            "/v1/events/stream.ndjson",
            get(event_stream::events_ndjson_handler),
        )
        .route("/v1/agents", get(agents_handler))
        .route("/v1/agents/{id}", get(agent_handler))
        .route(
            "/v1/agents/{id}/worktree-review",
            get(worktree_review::review_handler),
        )
        .route(
            "/v1/agents/{id}/worktree-merge",
            post(worktree_review::merge_handler),
        )
        .route(
            "/v1/worktrees/audit",
            get(worktree_maintenance::audit_handler),
        )
        .route(
            "/v1/agents/{id}/worktree-quarantine",
            post(worktree_maintenance::quarantine_handler),
        )
        .route(
            "/v1/workspaces",
            get(workspace_store::list_handler).post(workspace_store::register_handler),
        )
        .route(
            "/v1/workspaces/ensure",
            post(workspace_store::ensure_handler),
        )
        .route(
            "/v1/workspaces/{id}",
            get(workspace_store::get_handler).delete(workspace_store::remove_handler),
        )
        .route(
            "/v1/workspaces/{id}/activate",
            post(workspace_store::activate_handler),
        )
        .route(
            "/v1/agents/{id}/stop",
            post(agent_control::stop_agent_handler),
        )
        .route(
            "/v1/agents/{id}/retry",
            post(agent_control::retry_agent_handler),
        )
        .route(
            "/v1/agents/{id}/instructions",
            post(agent_control::instruct_agent_handler),
        )
        .route("/v1/diffs", get(diff_review::snapshot_handler))
        .route("/v1/diffs/{id}/content", get(diff_review::content_handler))
        .route(
            "/v1/diffs/{id}/reviews",
            get(diff_review::reviews_handler).post(diff_review::review_handler),
        )
        .route(
            "/v1/diffs/{id}/verifications",
            get(diff_review::verifications_handler).post(diff_review::verification_handler),
        )
        .route(
            "/v1/diffs/{id}/attributions",
            get(diff_review::attributions_handler),
        )
        .route(
            "/v1/diffs/{id}/commit-preview",
            get(diff_review::commit_preview_handler),
        )
        .route("/v1/diffs/{id}/revert", post(diff_review::revert_handler))
        .route("/v1/tasks", get(tasks_handler))
        .route("/v1/sessions", get(session_store::sessions_handler))
        .route(
            "/v1/sessions/search",
            get(session_store::search_sessions_handler),
        )
        .route(
            "/v1/sessions/{id}",
            get(session_store::session_handler).delete(session_store::delete_session_handler),
        )
        .route(
            "/v1/sessions/{id}/rename",
            post(session_store::rename_session_handler),
        )
        .route(
            "/v1/sessions/{id}/fork",
            post(session_store::fork_session_handler),
        )
        .route(
            "/v1/sessions/{id}/archive",
            post(session_store::archive_session_handler),
        )
        .route(
            "/v1/sessions/{id}/unarchive",
            post(session_store::unarchive_session_handler),
        )
        .route(
            "/v1/sessions/{id}/export",
            get(session_store::export_session_handler),
        )
        .route(
            "/v1/sessions/{id}/turns",
            get(session_store::turns_handler).post(session_store::create_turn_handler),
        )
        .route("/v1/turns/{id}", get(session_store::turn_handler))
        .route(
            "/v1/turns/{id}/stop",
            post(session_store::stop_turn_handler),
        )
        .route("/v1/tasks/{id}", get(task_handler))
        .route("/v1/tasks/{id}/stop", post(stop_task_handler))
        .route(
            "/v1/internal/tasks/{id}/agent-commands",
            get(agent_control::agent_commands_handler).post(agent_control::announce_profiles),
        )
        .route(
            "/v1/internal/tasks/{task_id}/agent-commands/{command_id}/resolve",
            post(agent_control::resolve_agent_command_handler),
        )
        .route(
            "/v1/internal/tasks/{id}/interactions",
            post(create_interaction_handler),
        )
        .route("/v1/internal/tasks", post(submit_task_handler))
        .route(
            "/v1/internal/sessions",
            post(session_store::create_session_handler),
        )
        .route("/v1/internal/shutdown", post(shutdown_handler))
        .route("/v1/internal/drain", post(drain_handler))
        .layer(middleware::from_fn(server_version_header))
        .layer(middleware::from_fn(idle_exit::track_connection))
        .layer(middleware::from_fn_with_state(
            server_state.connections.clone(),
            idle_exit::attach_connection_counter,
        ))
        .with_state(server_state.clone());
    // The secret-handling routes are not exposed on the Unix TCP listener.
    #[cfg(unix)]
    let local_app = app
        .clone()
        .merge(credential_bridge::routes().with_state(server_state));
    #[cfg(not(unix))]
    let (app, local_app) = {
        let app = app.merge(credential_bridge::routes().with_state(server_state));
        (app.clone(), app)
    };
    events.append(
        "daemon.started",
        format!("pid={} address={address}", std::process::id()),
    )?;
    eprintln!(
        "WillDeep Runtime Daemon {} listening on {} and local transport (pid {})",
        willdeep_core::VERSION,
        address,
        std::process::id()
    );
    let tcp_shutdown = shutdown_receiver.clone();
    let local_shutdown = shutdown_receiver.clone();
    let shutdown_deadline = shutdown_receiver;
    let tcp_server =
        axum::serve(listener, app).with_graceful_shutdown(wait_for_shutdown(tcp_shutdown));
    let local_app = local_app.layer(axum::Extension(control_api::LocalTransport));
    let local_server = axum::serve(local_listener, local_app)
        .with_graceful_shutdown(wait_for_shutdown(local_shutdown));
    let control_result = tokio::select! {
        result = async { tokio::try_join!(tcp_server, local_server) } => {
            result.map(|_| ()).context("run Runtime Daemon control servers")
        }
        _ = wait_for_shutdown_deadline(
            shutdown_deadline,
            Duration::from_secs(CONTROL_SERVER_SHUTDOWN_GRACE_SECONDS),
        ) => {
            eprintln!(
                "Runtime Daemon control connections exceeded the {}s shutdown grace; forcing them closed",
                CONTROL_SERVER_SHUTDOWN_GRACE_SECONDS,
            );
            Ok(())
        }
    };
    intake_service.shutdown().await;
    control_result?;
    tasks.cancel_all().await;
    events.append("daemon.stopped", format!("pid={}", std::process::id()))?;
    Ok(())
}

async fn finish_daemon_run(
    result: Result<()>,
    lock_heartbeat: tokio::task::JoinHandle<()>,
    cleanup: StateCleanup,
) -> Result<()> {
    lock_heartbeat.abort();
    // Cancellation does not interrupt a synchronous lease write already in flight.
    // Join before unlinking so its final rename cannot recreate the retired lease.
    let heartbeat_result = match lock_heartbeat.await {
        Ok(()) => Ok(()),
        Err(error) if error.is_cancelled() => Ok(()),
        Err(error) => Err(error).context("stop Runtime Daemon lease heartbeat"),
    };
    drop(cleanup);
    match (result, heartbeat_result) {
        (Ok(()), heartbeat_result) => heartbeat_result,
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(heartbeat_error)) => {
            eprintln!("Runtime Daemon shutdown also failed: {heartbeat_error:#}");
            Err(error)
        }
    }
}

async fn wait_for_shutdown_deadline(receiver: watch::Receiver<bool>, grace: Duration) {
    wait_for_shutdown(receiver).await;
    tokio::time::sleep(grace).await;
}

fn report_execution_resource_recovery(
    events: &EventLog,
    agents: &AgentStore,
    commands: &AgentCommandStore,
    tools: &tool_store::ToolStore,
) -> Result<()> {
    let mut rejected_spawns = HashSet::new();
    for command in commands.take_recovered_after_restart()? {
        events.append(
            "agent.command_rejected",
            format!(
                "task_id={} agent_id={} command_id={} kind={:?} reason=runtime_restarted",
                command.task_id, command.agent_id, command.id, command.kind
            ),
        )?;
        if command.kind == agent_control::AgentCommandKind::Spawn {
            rejected_spawns.insert(command.agent_id);
            agents.reject_external_child(
                command.agent_id,
                "Runtime restarted before external Agent spawn was applied".to_owned(),
            )?;
            events.append(
                "agent.spawn_rejected",
                format!(
                    "task_id={} agent_id={} command_id={} reason=runtime_restarted",
                    command.task_id, command.agent_id, command.id
                ),
            )?;
        }
    }
    for agent in agents.take_recovered_after_restart()? {
        if agent.parent_id.is_none() || rejected_spawns.contains(&agent.id) {
            continue;
        }
        events.append(
            "agent.interrupted",
            format!(
                "task_id={} agent_id={} parent_agent_id={} worktree_retained={} reason=runtime_restarted",
                agent.task_id,
                agent.id,
                agent.parent_id.expect("child Agent has parent ID"),
                agent.dedicated_worktree
            ),
        )?;
    }
    for tool in tools.take_recovered_after_restart()? {
        events.append(
            "tool.interrupted",
            format!(
                "session_id={} turn_id={} task_id={} agent_id={} tool_id={} reason=runtime_restarted",
                tool.session_id.map_or_else(|| "none".to_owned(), |id| id.to_string()),
                tool.turn_id.map_or_else(|| "none".to_owned(), |id| id.to_string()),
                tool.task_id,
                tool.agent_id,
                tool.id
            ),
        )?;
    }
    Ok(())
}

pub(crate) async fn wait_for_shutdown(mut shutdown: watch::Receiver<bool>) {
    if *shutdown.borrow() {
        return;
    }
    let _ = shutdown.changed().await;
}

async fn health(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    let mut response = Json(Health {
        status: if *state.work_gate.read().await {
            "draining"
        } else {
            "ok"
        }
        .to_owned(),
        version: willdeep_core::VERSION.to_owned(),
        pid: std::process::id(),
        uptime_seconds: now().saturating_sub(state.started_at),
        event_sequence: state.events.latest_sequence(),
    })
    .into_response();
    response.headers_mut().insert(
        SERVER_VERSION_HEADER,
        HeaderValue::from_static(willdeep_core::VERSION),
    );
    Ok(response)
}

async fn capabilities_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    let request_id = headers
        .get(REQUEST_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<uuid::Uuid>().ok());
    Ok(Json(willdeep_runtime_protocol::ApiResponse::ok(
        runtime_capabilities(&state),
        willdeep_core::VERSION,
        request_id,
    ))
    .into_response())
}

fn runtime_capabilities(state: &ServerState) -> willdeep_runtime_protocol::RuntimeCapabilities {
    let mut capabilities =
        willdeep_runtime_protocol::RuntimeCapabilities::current(willdeep_core::VERSION);
    match state.local_transport {
        Some(LocalTransportState::UnixSocket { .. }) => capabilities
            .transports
            .push(willdeep_runtime_protocol::TransportKind::UnixSocket),
        Some(LocalTransportState::WindowsNamedPipe { .. }) => capabilities
            .transports
            .push(willdeep_runtime_protocol::TransportKind::WindowsNamedPipe),
        None => {}
    }
    capabilities
}

async fn server_version_header(request: Request, next: middleware::Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        SERVER_VERSION_HEADER,
        HeaderValue::from_static(willdeep_core::VERSION),
    );
    response
}

async fn shutdown_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    authorize_internal(&state, &headers)?;
    *state.work_gate.write().await = true;
    crate::automations::cancel_all(&state.home);
    let tasks = state.tasks.clone();
    let shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        tasks.cancel_all().await;
        let _ = shutdown.send(true);
    });
    Ok(StatusCode::ACCEPTED.into_response())
}

async fn drain_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    authorize_internal(&state, &headers)?;
    if !state.tasks.tasks_awaiting_a_human().await.is_empty() {
        return Err(StatusCode::CONFLICT);
    }
    {
        let mut draining = state.work_gate.write().await;
        if crate::automations::running(&state.home) {
            return Err(StatusCode::CONFLICT);
        }
        if !*draining {
            *draining = true;
            state
                .events
                .append(
                    "daemon.draining",
                    format!(
                        "pid={} version={}",
                        std::process::id(),
                        willdeep_core::VERSION
                    ),
                )
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        }
    }
    let tasks = state.tasks.clone();
    let shutdown = state.shutdown.clone();
    let draining_state = state.clone();
    tokio::spawn(async move {
        if tasks.wait_until_idle_or_human_gate().await {
            let _ = shutdown.send(true);
            return;
        }
        *draining_state.work_gate.write().await = false;
        let _ = draining_state
            .events
            .append("daemon.drain_aborted", "reason=task_waiting_on_human");
        match draining_state.sessions.schedulable_sessions() {
            Ok(sessions) => {
                for session_id in sessions {
                    if let Err(error) = draining_state.tasks.schedule_session(session_id) {
                        eprintln!(
                            "reschedule queued Turns after drain abort for Session {session_id}: {}",
                            willdeep_core::judge::redact_credentials(&format!("{error:#}"))
                        );
                    }
                }
            }
            Err(error) => eprintln!(
                "list queued Runtime Turns after drain abort: {}",
                willdeep_core::judge::redact_credentials(&format!("{error:#}"))
            ),
        }
    });
    Ok(StatusCode::ACCEPTED.into_response())
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    after: u64,
    #[serde(default = "default_event_limit")]
    limit: usize,
}

fn default_event_limit() -> usize {
    200
}

async fn events_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    let events = state
        .events
        .read_after(query.after, query.limit.clamp(1, 1_000))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut response = Json(events).into_response();
    response.headers_mut().insert(
        SERVER_VERSION_HEADER,
        HeaderValue::from_static(willdeep_core::VERSION),
    );
    Ok(response)
}

async fn tasks_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    Ok(Json(state.tasks.list().await).into_response())
}

async fn agents_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    let agents = state
        .agents
        .list()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(agents).into_response())
}

async fn agent_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<uuid::Uuid>,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    state
        .agents
        .get(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(Json)
        .map(IntoResponse::into_response)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn task_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<uuid::Uuid>,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    state
        .tasks
        .get(id)
        .await
        .map(|task| Json(task).into_response())
        .ok_or(StatusCode::NOT_FOUND)
}

async fn submit_task_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(mut request): Json<SubmitTask>,
) -> Result<Response, StatusCode> {
    authorize_internal(&state, &headers)?;
    let work_guard = state.work_gate.read().await;
    if *work_guard {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let workspace = state
        .workspaces
        .ensure_registered(&request.workspace)
        .map_err(|error| {
            eprintln!("register submitted Runtime Workspace: {error:#}");
            StatusCode::BAD_REQUEST
        })?;
    request.workspace = workspace.root;
    if request.profile.is_none() {
        request.profile = workspace.provider_profile;
    }
    let task = state.tasks.submit(request).await.map_err(|error| {
        eprintln!("Runtime task submission failed: {error:#}");
        StatusCode::BAD_REQUEST
    })?;
    drop(work_guard);
    Ok((StatusCode::ACCEPTED, Json(task)).into_response())
}

async fn stop_task_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<uuid::Uuid>,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    state
        .tasks
        .cancel(id)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(Json)
        .map(IntoResponse::into_response)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn create_interaction_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(task_id): AxumPath<uuid::Uuid>,
    Json(request): Json<CreateInteraction>,
) -> Result<Response, StatusCode> {
    authorize_internal(&state, &headers)?;
    let receiver = state
        .tasks
        .create_linked_interaction(task_id, request.kind, request.action_id)
        .await
        .map_err(|error| {
            eprintln!("create Runtime interaction: {error:#}");
            StatusCode::BAD_REQUEST
        })?;
    receiver
        .await
        .map(Json)
        .map(IntoResponse::into_response)
        .map_err(|_| StatusCode::GONE)
}

fn authorize(state: &ServerState, headers: &HeaderMap) -> Result<(), StatusCode> {
    if headers
        .get(TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        == Some(state.token.as_str())
    {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

fn authorize_internal(state: &ServerState, headers: &HeaderMap) -> Result<(), StatusCode> {
    authorize(state, headers)?;
    internal_transport::authorize(headers)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Health {
    status: String,
    version: String,
    pid: u32,
    uptime_seconds: u64,
    #[serde(default)]
    event_sequence: u64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RuntimeDiagnostic {
    pub status: &'static str,
    pub version: Option<String>,
    pub uptime_seconds: Option<u64>,
    pub transport: Option<&'static str>,
}

pub(crate) async fn diagnostic(home: &Path) -> RuntimeDiagnostic {
    let path = DaemonPaths::new(home).state;
    let Ok(state) = load_state(&path) else {
        return RuntimeDiagnostic {
            status: "stopped",
            version: None,
            uptime_seconds: None,
            transport: None,
        };
    };
    let transport = match &state.local_transport {
        Some(LocalTransportState::UnixSocket { .. }) => "unix_socket",
        Some(LocalTransportState::WindowsNamedPipe { .. }) => "windows_named_pipe",
        None => "loopback_http",
    };
    match probe(&state).await {
        Ok(health) => RuntimeDiagnostic {
            status: "running",
            version: Some(health.version),
            uptime_seconds: Some(health.uptime_seconds),
            transport: Some(transport),
        },
        Err(_) => RuntimeDiagnostic {
            status: "stale",
            version: None,
            uptime_seconds: None,
            transport: Some(transport),
        },
    }
}

async fn probe(state: &DaemonState) -> Result<Health> {
    if state.schema != STATE_SCHEMA {
        bail!("unsupported state schema {}", state.schema);
    }
    Ok(runtime_client(state)?.get_json("/v1/health").await?)
}

async fn fetch_events(state: &DaemonState, after: u64) -> Result<Vec<RuntimeEvent>> {
    Ok(runtime_client(state)?
        .get_json(&format!("/v1/events?after={after}&limit=200"))
        .await?)
}

pub(crate) struct DaemonPaths {
    directory: PathBuf,
    state: PathBuf,
    log: PathBuf,
    events: PathBuf,
    pub(crate) tasks: PathBuf,
    tools: PathBuf,
    pub(crate) agents: PathBuf,
    agent_commands: PathBuf,
    idempotency: PathBuf,
    runtime_sessions: PathBuf,
    lock: PathBuf,
    pub(crate) interactions: PathBuf,
    local_socket: PathBuf,
}

impl DaemonPaths {
    pub(crate) fn new(home: &Path) -> Self {
        let directory = home.join("runtime");
        Self {
            state: directory.join("daemon.json"),
            log: directory.join("daemon.log"),
            events: directory.join("events.ndjson"),
            tasks: directory.join("tasks.json"),
            tools: directory.join("tools.json"),
            agents: directory.join("agents.json"),
            agent_commands: directory.join("agent-commands.json"),
            idempotency: directory.join("idempotency.json"),
            runtime_sessions: directory.join("sessions.json"),
            lock: directory.join("daemon.lock"),
            interactions: directory.join("interactions.json"),
            local_socket: directory.join("control.sock"),
            directory,
        }
    }
}

struct TaskManagerOptions {
    path: PathBuf,
    interactions_path: PathBuf,
    home: PathBuf,
    events: Arc<EventLog>,
    agents: Arc<AgentStore>,
    sessions: Arc<session_store::RuntimeSessionStore>,
    turn_scheduler: tokio::sync::mpsc::UnboundedSender<uuid::Uuid>,
    runtime_url: String,
    runtime_token: String,
}

mod task_manager;

fn validate_resolution(kind: &InteractionKind, resolution: &InteractionResolution) -> Result<()> {
    match (kind, resolution) {
        (InteractionKind::Approval { .. }, InteractionResolution::AllowOnce)
        | (InteractionKind::Approval { .. }, InteractionResolution::Deny)
        | (InteractionKind::Question { .. }, InteractionResolution::Answer(_)) => Ok(()),
        (
            InteractionKind::Approval {
                always_allow_available: true,
                ..
            },
            InteractionResolution::AlwaysAllow,
        )
        | (
            InteractionKind::Approval {
                task_allow_available: true,
                always_allow_available: true,
                ..
            },
            InteractionResolution::AllowTask,
        ) => Ok(()),
        _ => bail!("resolution does not match the pending interaction"),
    }
}

fn runtime_task_status_is_active(status: RuntimeTaskStatus) -> bool {
    matches!(
        status,
        RuntimeTaskStatus::Queued
            | RuntimeTaskStatus::Running
            | RuntimeTaskStatus::Cancelling
            | RuntimeTaskStatus::WaitingApproval
            | RuntimeTaskStatus::WaitingAnswer
    )
}

/// drain 该不该为这个状态的任务等下去。
///
/// 比[「还没到终态」][runtime_task_status_is_active]窄一圈，少的正是那两个在等人的
/// 状态。区别在于终点：排队、执行、取消中都会自己走到头，而等审批、等回答要等到
/// 有人来点一下——可能是十秒，也可能是这台机器今天没人再碰了。
///
/// 早先两者共用一个判定，于是一个卡在审批上的任务能把 `daemon upgrade` 无限期钉住，
/// 命令还一直宣称「it will stop after active work finishes」——那句话永远不会兑现。
/// 等人的任务不是在干活，是已经停下来了。
fn runtime_task_status_blocks_drain(status: RuntimeTaskStatus) -> bool {
    matches!(
        status,
        RuntimeTaskStatus::Queued | RuntimeTaskStatus::Running | RuntimeTaskStatus::Cancelling
    )
}

fn agent_status(status: RuntimeTaskStatus) -> RuntimeAgentStatus {
    match status {
        RuntimeTaskStatus::Queued => RuntimeAgentStatus::Queued,
        RuntimeTaskStatus::Running | RuntimeTaskStatus::Cancelling => RuntimeAgentStatus::Running,
        RuntimeTaskStatus::WaitingApproval => RuntimeAgentStatus::WaitingApproval,
        RuntimeTaskStatus::WaitingAnswer => RuntimeAgentStatus::WaitingAnswer,
        RuntimeTaskStatus::Completed => RuntimeAgentStatus::Completed,
        RuntimeTaskStatus::Partial => RuntimeAgentStatus::Partial,
        RuntimeTaskStatus::Failed => RuntimeAgentStatus::Failed,
        RuntimeTaskStatus::Cancelled => RuntimeAgentStatus::Cancelled,
        RuntimeTaskStatus::Interrupted => RuntimeAgentStatus::Interrupted,
    }
}

pub(crate) fn load_tasks(path: &Path) -> Result<HashMap<uuid::Uuid, RuntimeTask>> {
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let tasks: Vec<RuntimeTask> = serde_json::from_slice(&std::fs::read(path)?)?;
    Ok(tasks.into_iter().map(|task| (task.id, task)).collect())
}

fn persist_tasks(path: &Path, tasks: &HashMap<uuid::Uuid, RuntimeTask>) -> Result<()> {
    let mut tasks = tasks.values().cloned().collect::<Vec<_>>();
    tasks.sort_by_key(|task| task.created_at);
    write_json_atomic(path, &tasks)
}

pub(crate) fn load_interactions(path: &Path) -> Result<HashMap<uuid::Uuid, RuntimeInteraction>> {
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let interactions: Vec<RuntimeInteraction> = serde_json::from_slice(&std::fs::read(path)?)?;
    Ok(interactions
        .into_iter()
        .map(|interaction| (interaction.id, interaction))
        .collect())
}

fn persist_interactions(
    path: &Path,
    interactions: &HashMap<uuid::Uuid, RuntimeInteraction>,
) -> Result<()> {
    let mut interactions = interactions.values().cloned().collect::<Vec<_>>();
    interactions.sort_by_key(|interaction| interaction.created_at);
    write_json_atomic(path, &interactions)
}

struct StateCleanup {
    path: PathBuf,
    token: String,
    lock_path: PathBuf,
    lock_token: String,
    local_endpoint: Option<local_transport::EndpointCleanup>,
}

impl Drop for StateCleanup {
    fn drop(&mut self) {
        if load_state(&self.path).is_ok_and(|state| state.token == self.token) {
            let _ = std::fs::remove_file(&self.path);
        }
        drop(self.local_endpoint.take());
        remove_owned_lock(&self.lock_path, &self.lock_token);
    }
}

struct OwnedLockCleanup {
    path: PathBuf,
    token: String,
    armed: bool,
}

impl OwnedLockCleanup {
    fn new(path: PathBuf, token: String) -> Self {
        Self {
            path,
            token,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for OwnedLockCleanup {
    fn drop(&mut self) {
        if self.armed {
            remove_owned_lock(&self.path, &self.token);
        }
    }
}

fn load_state(path: &Path) -> Result<DaemonState> {
    let data = std::fs::read(path)
        .with_context(|| format!("read Runtime Daemon state at {}", path.display()))?;
    serde_json::from_slice(&data).context("parse Runtime Daemon state")
}

/// The desktop adapter follows the local event stream from outside the daemon
/// module. The state file holds the token, so it stays behind this module and
/// only the client comes out.
pub(crate) fn desktop_event_client(home: &Path) -> Result<willdeep_runtime_client::RuntimeClient> {
    runtime_client(&load_state(&DaemonPaths::new(home).state)?)
}

fn write_state(path: &Path, state: &DaemonState) -> Result<()> {
    write_json_atomic(path, state)
}

fn write_json_atomic<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<()> {
    let data = serde_json::to_vec_pretty(value)?;
    write_serialized_atomic(path, &data)
}

fn write_serialized_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    write_private(&temporary, data)?;
    if cfg!(windows) && path.exists() {
        std::fs::remove_file(path)?;
    }
    std::fs::rename(&temporary, path)?;
    Ok(())
}

fn acquire_daemon_lock(path: &Path) -> Result<DaemonLock> {
    if let Ok(existing) = load_daemon_lock(path) {
        if now().saturating_sub(existing.created_at) > LOCK_STALE_AFTER_SECONDS {
            try_remove_owned_lock(path, &existing.token)
                .context("remove stale Runtime Daemon lock")?;
        } else {
            bail!("Runtime Daemon lock already exists");
        }
    }
    let lock = DaemonLock {
        token: uuid::Uuid::new_v4().simple().to_string(),
        created_at: now(),
    };
    let data = serde_json::to_vec_pretty(&lock)?;
    write_private(path, &data).context("acquire Runtime Daemon single-instance lock")?;
    Ok(lock)
}

fn spawn_lock_heartbeat(path: PathBuf, token: String) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(LOCK_HEARTBEAT_SECONDS));
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Err(error) = refresh_daemon_lock(&path, &token) {
                eprintln!("refresh Runtime Daemon lease: {error:#}");
                break;
            }
        }
    })
}

fn refresh_daemon_lock(path: &Path, token: &str) -> Result<()> {
    refresh_daemon_lock_with_writer(path, token, write_json_atomic)
}

fn refresh_daemon_lock_with_writer(
    path: &Path,
    token: &str,
    write: impl FnOnce(&Path, &DaemonLock) -> Result<()>,
) -> Result<()> {
    let mut lock = load_daemon_lock(path)?;
    if lock.token != token {
        bail!("Runtime Daemon lease ownership changed");
    }
    lock.created_at = now();
    write(path, &lock)
}

fn load_daemon_lock(path: &Path) -> Result<DaemonLock> {
    serde_json::from_slice(&std::fs::read(path)?).context("parse Runtime Daemon lock")
}

fn remove_owned_lock(path: &Path, token: &str) {
    let _ = try_remove_owned_lock(path, token);
}

fn try_remove_owned_lock(path: &Path, token: &str) -> Result<()> {
    if load_daemon_lock(path).is_ok_and(|lock| lock.token == token) {
        std::fs::remove_file(path)
            .with_context(|| format!("remove Runtime Daemon lock at {}", path.display()))?;
    }
    Ok(())
}

fn append_log(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    private_options(&mut options);
    options
        .open(path)
        .with_context(|| format!("open Runtime Daemon log at {}", path.display()))
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    private_options(&mut options);
    let mut file = options.open(path)?;
    std::io::Write::write_all(&mut file, data)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(unix)]
fn private_options(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

#[cfg(not(unix))]
fn private_options(_options: &mut OpenOptions) {}

fn remove_stale_state(path: &Path) -> Result<()> {
    if path.exists() {
        std::fs::remove_file(path)
            .with_context(|| format!("remove stale Runtime Daemon state at {}", path.display()))?;
    }
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod readonly_query_tests;
#[cfg(test)]
mod tests;
