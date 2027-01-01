//! 审批档位与审批闸门。
//!
//! 档位与 macOS 版 WillDeep（Xedit `AgentApprovalMode`）逐档对齐，差别只在
//! 命名上保留了 CLI 已经发布过的配置写法：
//!
//! | 档位 | 文件写入（工作区内） | Shell | 网络 POST / MCP / 工作区外 |
//! |---|---|---|---|
//! | `read-only` | 拒绝 | 拒绝 | 拒绝 |
//! | `strict` | 每次问 | 每次问 | 每次问 |
//! | `smart` | 放行 | 静态规则 → AI 审核 → 问 | 问 |
//! | `workspace-write` | 放行 | 工作区内围栏写入直接放行；外部命令走 AI 审核，风险/不可用时问 | 外部访问走 AI 审核，风险/不可用时问 |
//! | `full-access` | 放行 | 放行；明确的项目内/临时目录清理免审，其余破坏性形态仍问 | 放行 |
//!
//! 档位在会话中途可以换：[`SharedApprovalMode`] 是一个原子量，TUI、Runtime
//! 与注册表持有同一份，切换后下一次工具调用就按新档位判。

use super::task_approval::TaskGrant;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    ApprovalDecision, ToolError, ToolRegistry, WEB_POST_SIGNATURE_PREFIX, command_signature,
    registrable_domain,
};
use crate::hooks::{HookEvent, HookPayload};
use crate::judge::{JudgeRequest, JudgeVerdict};
use crate::safety::CommandSafety;
use crate::sandbox::{SandboxPolicy, SandboxSpec};
use crate::types::ToolCall;

/// Why a command ran without an approval card — or why it needed one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalSource {
    /// The static classifier proved the command read-only or bounded.
    StaticAllowlist,
    /// The AI judge returned YES for this exact action.
    Judge,
    /// A rule the operator previously chose to always allow.
    AlwaysAllowList,
    /// Escalation only. The actual approver result is recorded separately.
    User,
    Approver(ApprovalDecision),
    ParentOnce,
    TaskGrant,
    TaskGrantsRevoked,
    WorkspaceWrite,
    /// No approval is required by design; the trace is the audit record.
    NotRequired,
    /// Workspace-write mode: the OS write fence contains the command and it
    /// does not visibly reach another host.
    WorkspaceAccess,
    /// Full-access mode: the operator chose to skip review.
    FullAccess,
    /// The operator switched the approval mode. `command` holds the new mode.
    ModeChange,
    ToolStart,
    ToolReceipt(&'static str),
}

impl ApprovalSource {
    /// An approval is not proof that the subsequent tool succeeded.
    pub fn outcome(self) -> &'static str {
        match self {
            Self::ToolStart => "requested",
            Self::ToolReceipt(status) => status,
            Self::User => "review_requested",
            Self::Approver(ApprovalDecision::Deny) => "deny",
            Self::Approver(ApprovalDecision::AlwaysAllow) => "always_allow",
            Self::Approver(ApprovalDecision::AllowTask) => "allow_task",
            Self::Approver(ApprovalDecision::AllowOnce) | Self::ParentOnce => "allow_once",
            Self::ModeChange => "mode_changed",
            Self::TaskGrantsRevoked => "revoked",
            Self::NotRequired => "not_required",
            _ => "allow",
        }
    }

    /// `approvals.jsonl` 里的来源名。与 Xedit 审计里的来源名保持同一套拼写。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StaticAllowlist => "static",
            Self::Judge => "judge",
            Self::AlwaysAllowList => "always-allow",
            Self::ToolStart => "tool-start",
            Self::ToolReceipt(_) => "tool-receipt",
            Self::User => "user",
            Self::Approver(_) => "approver",
            Self::ParentOnce => "parent-once",
            Self::TaskGrant => "task-grant",
            Self::TaskGrantsRevoked => "task-grants-revoked",
            Self::WorkspaceWrite => "workspace-write",
            Self::NotRequired => "not-required",
            Self::WorkspaceAccess => "workspace-access",
            Self::FullAccess => "full-access",
            Self::ModeChange => "mode-change",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalTrace {
    pub command: String,
    pub source: ApprovalSource,
    /// Short, user-facing explanation ("static allowlist: read-only",
    /// "judge unavailable: connection refused").
    pub detail: String,
}

tokio::task_local! {
    static CURRENT_ACTION: uuid::Uuid;
}

/// Unique to one tool attempt, independent of provider-supplied call IDs.
/// Task-local scopes also isolate nested foreground workers.
pub fn current_action_id() -> Option<uuid::Uuid> {
    CURRENT_ACTION.try_with(|id| *id).ok()
}

pub(super) type ApprovalReporter = Arc<dyn Fn(ApprovalTrace) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalMode {
    ReadOnly,
    Strict,
    Smart,
    WorkspaceAccess,
    FullAccess,
}

impl ApprovalMode {
    /// 会话里可以切换到的档位，按「从紧到松」排。`read-only` 不在其中：它是
    /// 工作区策略，不是会话偏好。
    pub const SELECTABLE: [Self; 4] = [
        Self::Strict,
        Self::Smart,
        Self::WorkspaceAccess,
        Self::FullAccess,
    ];

    /// Shift+Tab 循环的档位。刻意不含 `full-access`：一个手滑就交出整台机器
    /// 的快捷键，不该存在。
    pub const CYCLE: [Self; 3] = [Self::Strict, Self::Smart, Self::WorkspaceAccess];

    /// 配置文件、斜杠命令与 Runtime 协议共用的拼写。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Strict => "strict",
            Self::Smart => "smart",
            Self::WorkspaceAccess => "workspace-write",
            Self::FullAccess => "full-access",
        }
    }

    /// 接受规范拼写与历史别名。别名来自已经发布过的配置（`ask`、
    /// `auto-review`）和 Xedit 的档位名（`request-every-time`、`silent`）。
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "read-only" | "readonly" => Some(Self::ReadOnly),
            "strict" | "ask" | "request-every-time" => Some(Self::Strict),
            "smart" | "auto-review" => Some(Self::Smart),
            "workspace-write" | "workspace-access" | "workspace" => Some(Self::WorkspaceAccess),
            "full-access" | "full" | "silent" => Some(Self::FullAccess),
            _ => None,
        }
    }

    /// Shift+Tab 的下一档。不在循环里的档位（`full-access`、`read-only`）
    /// 回到循环的第一档，而不是继续放宽。
    pub fn next_in_cycle(self) -> Self {
        match Self::CYCLE.iter().position(|mode| *mode == self) {
            Some(index) => Self::CYCLE[(index + 1) % Self::CYCLE.len()],
            None => Self::CYCLE[0],
        }
    }

    fn to_bits(self) -> u8 {
        match self {
            Self::ReadOnly => 0,
            Self::Strict => 1,
            Self::Smart => 2,
            Self::WorkspaceAccess => 3,
            Self::FullAccess => 4,
        }
    }

    fn from_bits(bits: u8) -> Self {
        match bits {
            1 => Self::Strict,
            2 => Self::Smart,
            3 => Self::WorkspaceAccess,
            4 => Self::FullAccess,
            // 读到意外的值按最紧的档位处理：宁可多拦，不可多放。
            _ => Self::ReadOnly,
        }
    }
}

/// 可以在会话中途切换的审批档位。克隆出来的句柄共享同一个值。
#[derive(Clone, Debug)]
pub struct SharedApprovalMode(Arc<AtomicU64>);

impl SharedApprovalMode {
    pub fn new(mode: ApprovalMode) -> Self {
        Self(Arc::new(AtomicU64::new(u64::from(mode.to_bits()))))
    }

    pub fn get(&self) -> ApprovalMode {
        ApprovalMode::from_bits(self.revision() as u8)
    }

    /// Low byte is the mode. A stricter mode and back also revokes task grants.
    pub(crate) fn revision(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    /// Invalidate issued and pending task approvals without switching modes,
    /// even if another client is changing the low byte concurrently.
    pub fn revoke_task_grants(&self) {
        self.0.fetch_add(0x100, Ordering::SeqCst);
    }

    /// 返回切换前的档位。
    pub fn set(&self, mode: ApprovalMode) -> ApprovalMode {
        let old = self
            .0
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |old| {
                if old as u8 == mode.to_bits() {
                    Some(old)
                } else {
                    Some((old & !0xff).wrapping_add(0x100) | u64::from(mode.to_bits()))
                }
            })
            .expect("infallible mode update");
        ApprovalMode::from_bits(old as u8)
    }
}

// A replay decision needs a concrete target, not an entire request body.
// Show only known fields. Never serialize POST bodies, patches or plugin payloads.
fn replay_target(call: &ToolCall) -> Option<String> {
    let args = call.parsed_arguments().ok()?;
    let field = |key: &str| args.get(key).and_then(|item| item.as_str());
    let label = match call.name.as_str() {
        "run_command" | "monitor" => {
            let command = crate::judge::redact_credentials_preserving_layout(field("command")?);
            format!("cwd={:?}, command={command:?}", field("cwd").unwrap_or("."))
        }
        "create_file" | "edit_file" => format!("path={:?}", field("path")?),
        "web_fetch" => {
            let url = reqwest::Url::parse(field("url")?).ok()?;
            format!("POST to {}", url.origin().ascii_serialization())
        }
        "call_mcp_tool" => format!("tool={:?}", field("name")?),
        "spawn_agent" => format!("profile={:?}", field("profile")?),
        "send_session_message" | "continue_session" => {
            format!("session={:?}", field("session_id")?)
        }
        "send_agent_message" | "stop_agent" => format!("agent={:?}", field("agent_id")?),
        _ => return None,
    };
    Some(label)
}

// The approval file is shared across projects. A script with the same relative
// name in a different working directory must be approved independently.
fn scoped_command_signature(command: &str, cwd: &std::path::Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    let signature = command_signature(command)?;
    let directory = Sha256::digest(cwd.as_os_str().as_encoded_bytes());
    Some(format!("cwd:{directory:x}:{signature}"))
}

impl ToolRegistry {
    pub fn approval_mode(&self) -> ApprovalMode {
        if self.delegation_read_only {
            return ApprovalMode::ReadOnly;
        }
        if self.inherits_full_access() {
            return ApprovalMode::FullAccess;
        }
        self.approval_mode.get()
    }

    /// 父会话此刻是否处于 `full-access`。只对挂了父档位句柄的子 Agent 注册表有意义。
    pub(crate) fn inherits_full_access(&self) -> bool {
        self.parent_approval_mode
            .as_ref()
            .is_some_and(|parent| parent.get() == ApprovalMode::FullAccess)
    }

    /// 子 Agent 跟随父会话的 `full-access`：用户已经明确允许不审批，Worker 再弹
    /// 审批卡只会打断人。跟随是实时的——父会话切回别的档位，下一次工具调用起
    /// Worker 就回到自己工种的档位。
    pub fn with_parent_approval_mode(mut self, parent: SharedApprovalMode) -> Self {
        self.parent_approval_mode = Some(parent);
        self
    }

    /// 与本注册表共享的档位句柄。前端拿它切档，不必重建 Agent。
    pub fn approval_mode_handle(&self) -> SharedApprovalMode {
        self.approval_mode.clone()
    }

    /// 改用调用方持有的档位句柄。Runtime 用它让「正在跑的这一轮」也能切档。
    pub fn with_shared_approval_mode(mut self, mode: SharedApprovalMode) -> Self {
        self.approval_mode = mode;
        self
    }

    /// `workspace-write` 档使用的写入围栏。`None` 表示这台机器或这份配置
    /// 给不了围栏，此时该档对未分类的命令只能问人。
    pub fn with_workspace_sandbox(mut self, sandbox: Option<SandboxSpec>) -> Self {
        self.workspace_sandbox = sandbox;
        self
    }

    /// 当前档位实际套用的围栏。`full-access` 摘掉围栏——用户已经明确允许
    /// 工作区外写入，再让内核拦着只会得到一堆莫名其妙的失败。
    pub(crate) fn effective_sandbox(&self) -> SandboxSpec {
        match self.approval_mode() {
            ApprovalMode::FullAccess => SandboxSpec::new(SandboxPolicy::Off, []),
            ApprovalMode::WorkspaceAccess => self
                .workspace_sandbox
                .clone()
                .unwrap_or_else(|| self.sandbox.clone()),
            _ => self.sandbox.clone(),
        }
    }

    /// `full-access` 下直接放行并记一笔审计；其它档位返回 `false`，调用方
    /// 继续走原来的审批。
    pub(super) fn allowed_by_full_access(&self, action: &str) -> bool {
        if self.approval_mode() != ApprovalMode::FullAccess {
            return false;
        }
        self.report_approval(
            action,
            ApprovalSource::FullAccess,
            "full access: operator allows this without review".to_owned(),
        );
        true
    }

    pub(super) async fn require_mcp_approval(&self, name: &str) -> Result<(), ToolError> {
        self.require_external_tool_approval(name, "MCP", "mcp", || self.mcp.approval_scope(name))
            .await
    }

    pub(super) async fn require_plugin_tool_approval(&self, name: &str) -> Result<(), ToolError> {
        self.require_external_tool_approval(name, "plugin", "plugin-tool", || {
            match &self.declared_tools {
                Some(source) => source.approval_scope(name),
                None => Err(crate::mcp::McpError::UnknownTool(name.into())),
            }
        })
        .await
    }

    async fn require_external_tool_approval(
        &self,
        name: &str,
        kind: &str,
        prefix: &str,
        scope: impl Fn() -> Result<Option<String>, crate::mcp::McpError>,
    ) -> Result<(), ToolError> {
        let identity = scope()?;
        let action = format!("call {kind} tool: {name}");
        if !self.allowed_by_full_access(&action) {
            let key = match &identity {
                Some(binding) => format!("{prefix}:{name}@{binding}"),
                None => format!("{prefix}:{name}"),
            };
            self.require_rememberable_approval(&action, key).await?;
        }
        if self.approval_mode() == ApprovalMode::ReadOnly || scope()? != identity {
            return Err(ToolError::ApprovalDenied("Tool owner or permissions changed during review. Refresh the tool list before trying again.".into()));
        }
        Ok(())
    }

    pub(super) fn ensure_review_mode(&self, mode: ApprovalMode) -> Result<(), ToolError> {
        let current = self.approval_mode();
        if current != mode && current == ApprovalMode::ReadOnly {
            return Err(ToolError::ReadOnlyPolicy(
                "approval mode changed during review".into(),
            ));
        }
        if current != mode {
            return Err(ToolError::ApprovalDenied("Approval mode changed during review. Recheck this action under the current policy.".into()));
        }
        Ok(())
    }

    #[cfg(test)]
    async fn gate_main_command(&self, command: &str, description: &str) -> Result<(), ToolError> {
        self.gate_main_command_at(command, description, &self.workspace, None)
            .await
    }

    /// 主 Agent 的 Shell 审批。子 Agent 的几种收窄策略在调用方已经处理完。
    pub(super) async fn gate_main_command_at(
        &self,
        command: &str,
        description: &str,
        cwd: &std::path::Path,
        task: Option<&mut TaskGrant>,
    ) -> Result<(), ToolError> {
        let escalate = |registry: &Self, detail: String| {
            registry.report_approval(command, ApprovalSource::User, detail);
        };
        let mode = self.approval_mode();
        if let Some(reason) = self.verification_write_blocked_reason() {
            return Err(ToolError::VerificationDegraded {
                tool: "run_command".into(),
                reason,
            });
        }
        if mode == ApprovalMode::ReadOnly {
            return Err(ToolError::ReadOnlyPolicy("run_command".into()));
        }
        if mode == ApprovalMode::Strict {
            escalate(self, "strict approval mode".to_owned());
            return self.ask_for_command(command, description, cwd, None).await;
        }
        match crate::safety::classify_with_workspace_write(command, true) {
            CommandSafety::AlwaysSafe => {
                self.report_approval(
                    command,
                    ApprovalSource::StaticAllowlist,
                    "static rule: read-only or bounded workspace command".to_owned(),
                );
                return Ok(());
            }
            CommandSafety::AlwaysDangerous => {
                if mode == ApprovalMode::FullAccess
                    && crate::safety::allows_full_access_removal(command, cwd)
                {
                    self.report_approval(
                        command,
                        ApprovalSource::FullAccess,
                        "full access: literal cleanup confined to project descendants or temporary directories".to_owned(),
                    );
                    return Ok(());
                }
                // Other destructive shapes never reach the AI judge.
                escalate(
                    self,
                    "static rule: destructive or sensitive command, judge bypassed".to_owned(),
                );
                return self
                    .require_approval(&format!("run command: {description}"), false)
                    .await;
            }
            CommandSafety::NeedsJudgment => {}
        }

        if let Some(signature) = scoped_command_signature(command, cwd)
            && self
                .always_allowed
                .lock()
                .expect("always allow rules")
                .contains(&signature)
        {
            self.report_approval(
                command,
                ApprovalSource::AlwaysAllowList,
                "operator marked this exact command always-allowed".to_owned(),
            );
            return Ok(());
        }

        match mode {
            ApprovalMode::FullAccess => {
                self.report_approval(
                    command,
                    ApprovalSource::FullAccess,
                    "full access: operator allows commands without review".to_owned(),
                );
                return Ok(());
            }
            ApprovalMode::WorkspaceAccess => match self.gate_workspace_command(command) {
                Some(true) => return Ok(()),
                Some(false) => {}
                None => {
                    escalate(
                            self,
                            "workspace write: no OS write fence, cannot prove the command stays in the workspace"
                                .to_owned(),
                        );
                    return self.ask_for_command(command, description, cwd, None).await;
                }
            },
            _ => {}
        }

        // Provider redaction is a last line of defense. A custom or local
        // judge must never receive an inline credential either.
        if super::child_command_is_sensitive(command) || super::contains_sensitive_command(command)
        {
            escalate(
                self,
                "credential-sensitive action, AI review skipped".into(),
            );
            return self.ask_for_command(command, description, cwd, None).await;
        }
        if let Some(grant) = task.as_deref() {
            if grant.allowed() {
                let mut detail =
                    "same local check approved for this task, network disabled".to_owned();
                if let Some(note) = grant.review_note() {
                    detail.push_str(&format!(" · {note}"));
                }
                self.report_approval(command, ApprovalSource::TaskGrant, detail);
                return Ok(());
            }
            // A judge that only sees "npm test" cannot approve a change
            // to the scripts behind the user's previous task decision.
            if !grant.can_offer() || grant.revoked() {
                escalate(
                    self,
                    if grant.revoked() {
                        "package scripts changed or became unverifiable, task grant revoked".into()
                    } else {
                        "package script not verified for reuse, one-time review required".into()
                    },
                );
                return self.ask_for_command(command, description, cwd, task).await;
            }
        }
        let Some(judge) = &self.safety_judge else {
            escalate(self, "no AI judge configured".to_owned());
            return self.ask_for_command(command, description, cwd, task).await;
        };
        let mut task_context = self.task_context.lock().expect("task context").clone();
        if let Ok(relative) = cwd.strip_prefix(&self.workspace)
            && !relative.as_os_str().is_empty()
        {
            // The provider sends only a bounded task excerpt. Keep cwd visible
            // even when the operator supplied a long task.
            task_context =
                format!("Working directory relative to workspace: {relative:?}\n{task_context}");
        }
        let verdict = judge
            .judge(JudgeRequest {
                tool: "run_command".to_owned(),
                command: command.to_owned(),
                task_context,
            })
            .await;
        // The judge model goes into every trace, not just the failures: an
        // operator comparing "why does the CLI ask more than the app" needs to
        // see which model answered, and a silent model swap is otherwise
        // invisible in the audit trail.
        self.ensure_review_mode(mode)?;
        let model = judge.model();
        match verdict {
            JudgeVerdict::Allow => {
                self.report_approval(
                    command,
                    ApprovalSource::Judge,
                    format!("AI review ({model}): bounded and consistent with the current task"),
                );
                self.fire_approval_resolved("run_command", command, "allow", "judge")
                    .await;
                Ok(())
            }
            JudgeVerdict::Deny => {
                escalate(self, format!("AI review ({model}) declined"));
                self.ask_for_command(command, description, cwd, task).await
            }
            JudgeVerdict::Unavailable(reason) => {
                escalate(self, format!("AI review ({model}) unavailable: {reason}"));
                self.ask_for_command(command, description, cwd, task).await
            }
        }
    }

    /// 工作区内、确实被 OS 围栏约束的命令可免审。越界命令返回 false，
    /// 继续走与 smart 相同的 AI 审核；没有判官或判官不确定时再请求用户确认。
    fn gate_workspace_command(&self, command: &str) -> Option<bool> {
        let fence = self.effective_sandbox();
        if !fence.policy.is_enforcing() || !crate::sandbox::available() {
            return None;
        }
        if crate::safety::reaches_outside_workspace(command) {
            return Some(false);
        }
        self.report_approval(
            command,
            ApprovalSource::WorkspaceAccess,
            "workspace write: contained by the OS write fence".to_owned(),
        );
        Some(true)
    }

    /// 网络围栏的逃生口：模型声明这条命令必须联网。放不放只有人能定——判官判的
    /// 是命令危不危险，不是「要不要把围栏的网打开」；`full-access` 本来就没有围栏。
    /// 「始终允许」记的是带 `network:` 前缀的规范化命令，与不联网的同一条命令分开记。
    pub(super) async fn gate_network_escalation(
        &self,
        command: &str,
        description: &str,
        cwd: &std::path::Path,
    ) -> Result<(), ToolError> {
        let action = format!("allow network access for command: {description}");
        if self.allowed_by_full_access(&action) {
            return Ok(());
        }
        let signature = scoped_command_signature(command, cwd);
        if self.approval_mode() == ApprovalMode::Strict
            || !signature.as_ref().is_some_and(|key| {
                self.always_allowed
                    .lock()
                    .expect("always allow rules")
                    .contains(&format!("network:{key}"))
            })
        {
            self.report_approval(
                command,
                ApprovalSource::User,
                "network fence: the command declared it must reach the network".to_owned(),
            );
        }
        match signature {
            Some(signature) => {
                self.require_rememberable_approval(&action, format!("network:{signature}"))
                    .await
            }
            None => self.require_approval(&action, false).await,
        }
    }

    async fn ask_for_command(
        &self,
        command: &str,
        description: &str,
        cwd: &std::path::Path,
        task: Option<&mut TaskGrant>,
    ) -> Result<(), ToolError> {
        let review = crate::safety::classify_with_workspace_write(command, false)
            == CommandSafety::AlwaysSafe;
        let mut action = format!("run command: {description}");
        if let Some(grant) = task.as_deref() {
            if let Some(note) = grant.review_note() {
                action.push('\n');
                action.push_str(&note);
            }
            if !grant.can_offer() {
                return self.require_approval(&action, false).await;
            }
        }
        match scoped_command_signature(command, cwd) {
            Some(signature) => {
                self.require_rememberable_with_review(&action, signature, review, task)
                    .await
            }
            None => {
                self.require_approval_with_review(&action, false, review)
                    .await
            }
        }
    }

    pub(crate) async fn trace_action(
        &self,
        call: &ToolCall,
        action: impl Future<Output = Result<super::ToolOutput, ToolError>>,
    ) -> Result<super::ToolOutput, ToolError> {
        if self.approval_reporter.is_none() {
            return action.await;
        }
        CURRENT_ACTION
            .scope(uuid::Uuid::new_v4(), async {
                let tracked = matches!(
                    call.name.as_str(),
                    "run_command"
                        | "monitor"
                        | "spawn_agent"
                        | "start_session"
                        | "ask_user"
                        | "web_fetch"
                        | "configuration_write"
                        | "plugin_settings_write"
                        | "call_mcp_tool"
                        | "create_file"
                        | "edit_file"
                        | "file_changes"
                        | "workflow_control"
                        | "schedule_task"
                        | "manage_scheduled_task"
                        | "complete_scheduled_task"
                        | "send_session_message"
                        | "continue_session"
                        | "create_worktree"
                        | "agent_library_manage"
                        | "browser"
                        | "lsp"
                        | "ast_grep"
                ) || call.name.starts_with("plugin__")
                    || call.name.starts_with("mcp__");
                let started = std::time::Instant::now();
                if tracked {
                    self.report_approval(
                        &call.name,
                        ApprovalSource::ToolStart,
                        "tool attempt before policy checks".into(),
                    );
                }
                let result = action.await;
                if tracked {
                    let status = match &result {
                        Ok(_) => "returned",
                        Err(
                            ToolError::ApprovalDenied(_)
                            | ToolError::ReadOnlyPolicy(_)
                            | ToolError::VerificationDegraded { .. }
                            | ToolError::HookDenied(_),
                        ) => "blocked",
                        Err(
                            ToolError::PostOutcomeUnknown(_)
                            | ToolError::Mcp(crate::mcp::McpError::Timeout(_)),
                        ) => "unknown",
                        Err(_) => "error",
                    };
                    let category = result
                        .as_ref()
                        .err()
                        .map_or("tool_return", ToolError::class);
                    self.report_approval(
                        &call.name,
                        ApprovalSource::ToolReceipt(status),
                        format!("{category} elapsed_ms={}", started.elapsed().as_millis()),
                    );
                }
                result
            })
            .await
    }

    pub(super) fn report_approval(&self, command: &str, source: ApprovalSource, detail: String) {
        let Some(reporter) = &self.approval_reporter else {
            return;
        };
        reporter(ApprovalTrace {
            command: command.to_owned(),
            source,
            detail,
        });
    }

    /// POST 是对外写操作，除 `full-access` 外所有审批模式都要过一遍，
    /// `read-only` 策略直接拒。
    ///
    /// 「始终允许」按注册域名收敛，而不是像 shell 命令那样逐字记：POST 的 URL
    /// 常带一次性 id、body 每次都不同，逐字规则下一次就对不上，等于没有。规则
    /// 里只有域名，body 中的密钥不会被写进 always-allow.json。
    pub(super) async fn require_web_post_approval(
        &self,
        url: &reqwest::Url,
        body_bytes: usize,
        content_type: &str,
    ) -> Result<(), ToolError> {
        if let Some(reason) = self.verification_write_blocked_reason() {
            return Err(ToolError::VerificationDegraded {
                tool: format!("web_fetch POST to {url}"),
                reason,
            });
        }
        if self.approval_mode() == ApprovalMode::ReadOnly {
            return Err(ToolError::ReadOnlyPolicy(format!("POST to {url}")));
        }
        if self.allowed_by_full_access(&format!("POST to {url}")) {
            return Ok(());
        }
        let domain = registrable_domain(url);
        let description = format!(
            "POST to {url}\nbody: {body_bytes} B ({content_type})\nAlways allow scope: every POST to {domain}"
        );
        self.require_rememberable_approval(
            &description,
            format!("{WEB_POST_SIGNATURE_PREFIX}{domain}"),
        )
        .await
    }

    /// 只读的公网抓取（web_fetch / web_search）不改动本地状态，SSRF 目标已被
    /// `validate_public_url` 拦下，所以只有 Strict 模式才逐次询问。
    pub(super) async fn require_network_read_approval(
        &self,
        description: &str,
    ) -> Result<(), ToolError> {
        if self.approval_mode() != ApprovalMode::Strict {
            return Ok(());
        }
        self.require_approval(description, false).await
    }

    /// Record the approver's decision before callers apply replay or persistence rules.
    /// A returned Deny may also mean cancellation or a noninteractive approver.
    async fn resolve_approval(
        &self,
        description: &str,
        always_allow_available: bool,
    ) -> Result<ApprovalDecision, ToolError> {
        self.resolve_approval_with_review(description, always_allow_available, false, false)
            .await
    }

    async fn resolve_approval_with_review(
        &self,
        description: &str,
        always_allow_available: bool,
        allow_delayed_review: bool,
        task_allow_available: bool,
    ) -> Result<ApprovalDecision, ToolError> {
        let mode = self.approval_mode();
        let decision = self
            .approver
            .approve_with_scope(
                description,
                always_allow_available,
                allow_delayed_review,
                task_allow_available,
            )
            .await;
        let decision = match decision {
            ApprovalDecision::AllowTask if !task_allow_available => ApprovalDecision::Deny,
            other => other,
        };
        if let Err(error) = self.ensure_review_mode(mode) {
            self.report_approval(
                description,
                ApprovalSource::Approver(ApprovalDecision::Deny),
                "approval mode changed while waiting for a decision".into(),
            );
            return Err(error);
        }
        let outcome = match decision {
            ApprovalDecision::AllowOnce => "allow_once",
            ApprovalDecision::AllowTask => "allow_task",
            ApprovalDecision::AlwaysAllow => "always_allow",
            ApprovalDecision::Deny => "deny",
        };
        self.report_approval(
            description,
            ApprovalSource::Approver(decision),
            format!(
                "{} approval response: {outcome}",
                self.approval_mode().as_str()
            ),
        );
        self.fire_approval_resolved(description, description, outcome, "approver")
            .await;
        self.ensure_review_mode(mode)?;
        Ok(decision)
    }

    async fn fire_approval_resolved(
        &self,
        action: &str,
        detail: &str,
        outcome: &str,
        source: &str,
    ) {
        if self.delegation_read_only || !self.hooks.has_event(HookEvent::ApprovalResolved) {
            return;
        }
        // Approval action names may themselves include command arguments or URLs.
        let mut payload = HookPayload::new(HookEvent::ApprovalResolved)
            .with_tool(crate::judge::redact_credentials(action), detail)
            .with_session(
                self.session_id.clone(),
                Some(self.workspace.display().to_string()),
            )
            .with_outcome(outcome);
        payload.extra.insert("source".to_owned(), source.to_owned());
        payload
            .extra
            .insert("mode".to_owned(), self.approval_mode().as_str().to_owned());
        // This observer cannot change a decision that has already been made.
        let _ = self.hooks.fire(HookEvent::ApprovalResolved, &payload).await;
    }

    pub(super) async fn require_interactive_approval(
        &self,
        description: &str,
    ) -> Result<(), ToolError> {
        match self.resolve_approval(description, false).await? {
            ApprovalDecision::AllowOnce | ApprovalDecision::AlwaysAllow => Ok(()),
            ApprovalDecision::Deny | ApprovalDecision::AllowTask => {
                Err(ToolError::ApprovalDenied(description.to_owned()))
            }
        }
    }

    pub(super) async fn require_approval(
        &self,
        description: &str,
        workspace_write: bool,
    ) -> Result<(), ToolError> {
        self.require_approval_with_review(description, workspace_write, false)
            .await
    }

    async fn require_approval_with_review(
        &self,
        description: &str,
        workspace_write: bool,
        allow_delayed_review: bool,
    ) -> Result<(), ToolError> {
        let workspace_write_allowed = workspace_write
            && matches!(
                self.approval_mode(),
                ApprovalMode::Smart | ApprovalMode::WorkspaceAccess | ApprovalMode::FullAccess
            );
        if workspace_write_allowed {
            self.report_approval(
                description,
                ApprovalSource::WorkspaceWrite,
                format!(
                    "{}: bounded workspace operation",
                    self.approval_mode().as_str()
                ),
            );
            return Ok(());
        }
        match self
            .resolve_approval_with_review(description, false, allow_delayed_review, false)
            .await?
        {
            ApprovalDecision::AllowOnce | ApprovalDecision::AlwaysAllow => Ok(()),
            ApprovalDecision::Deny | ApprovalDecision::AllowTask => {
                Err(ToolError::ApprovalDenied(description.to_owned()))
            }
        }
    }

    pub(crate) async fn approve_uncertain_replay(&self, call: &ToolCall) -> Result<(), ToolError> {
        if call.name == "configuration_write" {
            // A recovered Runtime has no in-memory plan from the old host. Do
            // not ask for a retry that the target/policy already forbids.
            self.configuration_write_description(call)?;
        }
        let target = replay_target(call)
            .map(|label| format!(" ({label})"))
            .unwrap_or_default();
        let description = format!(
            "Retry {}{target} with the same arguments as an interrupted call whose effects are unknown? This may repeat an external or file side effect. Approval applies only to this attempt.",
            call.name
        );
        match self.resolve_approval(&description, false).await? {
            ApprovalDecision::AllowOnce => Ok(()),
            _ => Err(ToolError::ApprovalDenied(
                "uncertain replay requires one-time approval".into(),
            )),
        }
    }

    pub(super) async fn require_rememberable_approval(
        &self,
        description: &str,
        signature: String,
    ) -> Result<(), ToolError> {
        self.require_rememberable_with_review(description, signature, false, None)
            .await
    }

    async fn require_rememberable_with_review(
        &self,
        description: &str,
        signature: String,
        allow_delayed_review: bool,
        task: Option<&mut TaskGrant>,
    ) -> Result<(), ToolError> {
        // Strict always asks, even if a previous mode or another client saved a rule.
        if self.approval_mode() == ApprovalMode::Strict {
            return self
                .require_approval_with_review(description, false, allow_delayed_review)
                .await;
        }
        if self
            .always_allowed
            .lock()
            .expect("always allow rules")
            .contains(&signature)
        {
            self.report_approval(
                description,
                ApprovalSource::AlwaysAllowList,
                "operator previously allowed this scope".into(),
            );
            return Ok(());
        }
        match self
            .resolve_approval_with_review(description, true, allow_delayed_review, task.is_some())
            .await?
        {
            ApprovalDecision::AllowOnce => Ok(()),
            ApprovalDecision::AllowTask => {
                let grant =
                    task.ok_or_else(|| ToolError::ApprovalDenied(description.to_owned()))?;
                grant.allow(self)
            }
            ApprovalDecision::AlwaysAllow => {
                // Only pre-commit failures deny this attempt. A committed rule
                // remains active when directory durability is unconfirmed.
                self.persist_always_allowed(signature)
                    .await?
                    .warn_if_unconfirmed();
                Ok(())
            }
            ApprovalDecision::Deny => Err(ToolError::ApprovalDenied(description.to_owned())),
        }
    }
}

#[path = "always_allow.rs"]
mod always_allow;

#[cfg(test)]
#[path = "approval_hook_tests.rs"]
mod hook_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_names_and_published_aliases() {
        for mode in [
            ApprovalMode::ReadOnly,
            ApprovalMode::Strict,
            ApprovalMode::Smart,
            ApprovalMode::WorkspaceAccess,
            ApprovalMode::FullAccess,
        ] {
            assert_eq!(ApprovalMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(ApprovalMode::parse("ask"), Some(ApprovalMode::Strict));
        assert_eq!(
            ApprovalMode::parse("auto-review"),
            Some(ApprovalMode::Smart)
        );
        assert_eq!(
            ApprovalMode::parse("workspace_access"),
            Some(ApprovalMode::WorkspaceAccess)
        );
        assert_eq!(
            ApprovalMode::parse(" Full "),
            Some(ApprovalMode::FullAccess)
        );
        assert_eq!(ApprovalMode::parse("yolo"), None);
    }

    #[test]
    fn cycle_never_lands_on_full_access() {
        let mut mode = ApprovalMode::FullAccess;
        for _ in 0..10 {
            mode = mode.next_in_cycle();
            assert_ne!(mode, ApprovalMode::FullAccess);
        }
        assert_eq!(
            ApprovalMode::Smart.next_in_cycle(),
            ApprovalMode::WorkspaceAccess
        );
        assert_eq!(
            ApprovalMode::WorkspaceAccess.next_in_cycle(),
            ApprovalMode::Strict
        );
    }

    use crate::judge::SafetyJudge;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    /// 被问到就数一次；只要被请到，这一档就没做到「不过 AI」。
    struct CountingJudge(Arc<AtomicUsize>);

    #[async_trait::async_trait]
    impl SafetyJudge for CountingJudge {
        async fn judge(&self, _request: JudgeRequest) -> JudgeVerdict {
            self.0.fetch_add(1, Ordering::SeqCst);
            JudgeVerdict::Allow
        }
    }

    fn fixture(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("willdeep-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create fixture workspace");
        path
    }

    fn command(text: &str) -> ToolCall {
        ToolCall {
            id: "call".to_owned(),
            name: "run_command".to_owned(),
            arguments: serde_json::json!({ "command": text }).to_string(),
        }
    }

    fn traced(registry: ToolRegistry) -> (ToolRegistry, Arc<Mutex<Vec<ApprovalTrace>>>) {
        let traces = Arc::new(Mutex::new(Vec::new()));
        let sink = traces.clone();
        let registry = registry.with_approval_reporter(move |trace| {
            sink.lock().expect("traces").push(trace);
        });
        (registry, traces)
    }

    #[tokio::test]
    async fn captured_queries_follow_the_approval_mode_without_executing_them() {
        let root = fixture("captured-query-approval");
        let query = r#"code=$(curl -s -o /tmp/x.json "$B$u"); echo "$(wc -c </tmp/x.json)""#;
        let judged = Arc::new(AtomicUsize::new(0));
        let registry = ToolRegistry::new(&root, ApprovalMode::FullAccess)
            .unwrap()
            .with_safety_judge(Arc::new(CountingJudge(judged.clone())));
        registry.gate_main_command(query, "query").await.unwrap();
        assert_eq!(judged.load(Ordering::SeqCst), 0);
        for command in [
            "echo $(rm -rf build)",
            "echo $(echo $(rm -rf build))",
            "code=$(curl https://example.com); rm -rf build",
        ] {
            assert!(matches!(
                registry.gate_main_command(command, "destructive").await,
                Err(ToolError::ApprovalDenied(_))
            ));
        }
        assert_eq!(judged.load(Ordering::SeqCst), 0);
        let smart = ToolRegistry::new(&root, ApprovalMode::Smart)
            .unwrap()
            .with_safety_judge(Arc::new(CountingJudge(judged.clone())));
        smart.gate_main_command(query, "query").await.unwrap();
        assert_eq!(judged.load(Ordering::SeqCst), 1);
        let strict = ToolRegistry::new(&root, ApprovalMode::Strict).unwrap();
        assert!(matches!(
            strict.gate_main_command(query, "query").await,
            Err(ToolError::ApprovalDenied(_))
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 默认审批器一律拒绝，所以「命令跑了」就等于「没问人」。
    #[tokio::test]
    async fn full_access_skips_review_but_not_the_destructive_denylist() {
        let root = fixture("full-access");
        let judged = Arc::new(AtomicUsize::new(0));
        let (registry, traces) = traced(
            ToolRegistry::new(&root, ApprovalMode::FullAccess)
                .expect("registry")
                .with_safety_judge(Arc::new(CountingJudge(judged.clone()))),
        );
        // Windows PowerShell 5.1 的 `>` 写出 UTF-16；这里要的只是「一条没归类的写命令」。
        let write = if cfg!(windows) {
            "Set-Content -Path out.txt -Value hi -NoNewline"
        } else {
            "printf hi > out.txt"
        };
        registry
            .execute(&command(write))
            .await
            .expect("unclassified command runs without asking");
        assert_eq!(std::fs::read_to_string(root.join("out.txt")).unwrap(), "hi");
        assert_eq!(judged.load(Ordering::SeqCst), 0);
        assert!(
            traces
                .lock()
                .unwrap()
                .iter()
                .any(|trace| trace.source == ApprovalSource::FullAccess)
        );

        let destructive = registry
            .execute(&command(&format!("rm -rf '{}'", root.display())))
            .await;
        assert!(matches!(destructive, Err(ToolError::ApprovalDenied(_))));
        assert!(root.join("out.txt").exists());
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn full_access_bounded_cleanup_runs_without_human_or_judge() {
        let root = fixture("bounded-cleanup");
        let temp = fixture("cleanup-target");
        std::fs::create_dir_all(root.join("build/nested")).unwrap();
        std::fs::write(root.join("build/nested/artifact"), "fixture").unwrap();
        let judged = Arc::new(AtomicUsize::new(0));
        let (registry, traces) = traced(
            ToolRegistry::new(&root, ApprovalMode::FullAccess)
                .unwrap()
                .with_safety_judge(Arc::new(CountingJudge(judged.clone()))),
        );
        registry
            .execute(&command(&format!(
                "rm -rf -- build '{}'\ncd '{}'\necho done | head -1",
                temp.display(),
                root.display()
            )))
            .await
            .expect("bounded cleanup must not ask");
        assert!(!root.join("build").exists());
        assert!(!temp.exists());
        assert_eq!(judged.load(Ordering::SeqCst), 0);
        assert!(traces.lock().unwrap().iter().any(|trace| {
            trace.source == ApprovalSource::FullAccess && trace.detail.contains("literal cleanup")
        }));
        for mode in [
            ApprovalMode::Strict,
            ApprovalMode::Smart,
            ApprovalMode::WorkspaceAccess,
        ] {
            let registry = ToolRegistry::new(&root, mode).unwrap();
            assert!(matches!(
                registry.gate_main_command("rm -rf build", "cleanup").await,
                Err(ToolError::ApprovalDenied(_))
            ));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bounded_cleanup_follows_full_access_without_widening_child_duties() {
        let root = fixture("bounded-child-cleanup");
        let registry = ToolRegistry::new(&root, ApprovalMode::FullAccess).unwrap();
        registry
            .approve_subagent_command("rm -rf build")
            .await
            .unwrap();
        assert!(registry.approve_subagent_command("rm -rf .").await.is_err());
        let parent = SharedApprovalMode::new(ApprovalMode::FullAccess);
        let child = ToolRegistry::new(&root, ApprovalMode::Smart)
            .unwrap()
            .with_reviewed_subagent_shell(true)
            .with_parent_approval_mode(parent.clone());
        child.gate_command("rm -rf build", "cleanup").await.unwrap();
        assert!(child.gate_command("rm -rf .", "cleanup").await.is_err());
        parent.set(ApprovalMode::Smart);
        assert!(child.gate_command("rm -rf build", "cleanup").await.is_err());
        parent.set(ApprovalMode::FullAccess);
        let verifier = ToolRegistry::new(&root, ApprovalMode::Smart)
            .unwrap()
            .with_command_allowlist(Some(std::collections::HashSet::from([
                "echo verified".to_owned()
            ])))
            .with_parent_approval_mode(parent);
        assert!(
            verifier
                .gate_command("rm -rf build", "cleanup")
                .await
                .is_err()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn workspace_write_without_a_fence_still_asks_before_unbounded_writes() {
        let root = fixture("workspace-no-fence");
        let judged = Arc::new(AtomicUsize::new(0));
        let registry = ToolRegistry::new(&root, ApprovalMode::WorkspaceAccess)
            .expect("registry")
            .with_safety_judge(Arc::new(CountingJudge(judged.clone())));
        let asked = registry.execute(&command("printf hi > out.txt")).await;
        assert!(matches!(asked, Err(ToolError::ApprovalDenied(_))));
        assert_eq!(judged.load(Ordering::SeqCst), 0);
        registry
            .execute(&command("ls"))
            .await
            .expect("static-safe command still runs");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[tokio::test]
    async fn workspace_write_runs_fenced_commands_and_judges_external_ones() {
        if !crate::sandbox::available() {
            eprintln!("skipping: no OS sandbox backend on this machine");
            return;
        }
        let root = fixture("workspace-fence");
        let judged = Arc::new(AtomicUsize::new(0));
        let fence = SandboxSpec::new(
            SandboxPolicy::WorkspaceWrite,
            [root.clone(), std::env::temp_dir()],
        );
        let (registry, traces) = traced(
            ToolRegistry::new(&root, ApprovalMode::WorkspaceAccess)
                .expect("registry")
                .with_workspace_sandbox(Some(fence))
                .with_safety_judge(Arc::new(CountingJudge(judged.clone()))),
        );
        registry
            .execute(&command("printf hi > out.txt"))
            .await
            .expect("fenced workspace command runs");
        assert!(
            traces
                .lock()
                .unwrap()
                .iter()
                .any(|trace| trace.source == ApprovalSource::WorkspaceAccess)
        );
        registry
            .gate_main_command("curl -s https://example.invalid/", "fetch remote page")
            .await
            .expect("external command should use the AI judge");
        assert_eq!(judged.load(Ordering::SeqCst), 1);
        assert!(
            traces
                .lock()
                .unwrap()
                .iter()
                .any(|trace| trace.source == ApprovalSource::Judge)
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    /// 网络围栏的逃生口：断网的围栏下 `network: true` 要问人；默认审批器拒绝，
    /// 所以命令没跑、审计里留了一笔「命令声明要联网」；同一条命令不带 `network`
    /// 照常在围栏里跑。
    #[tokio::test]
    async fn network_escalation_asks_the_user_and_is_audited() {
        if !crate::sandbox::available() {
            eprintln!("skipping: no OS sandbox backend on this machine");
            return;
        }
        let root = fixture("network-escalation");
        let fence = SandboxSpec::new(
            SandboxPolicy::WorkspaceWrite,
            [root.clone(), std::env::temp_dir()],
        )
        .with_network(crate::sandbox::NetworkPolicy::Deny);
        let (registry, traces) = traced(
            ToolRegistry::new(&root, ApprovalMode::WorkspaceAccess)
                .expect("registry")
                .with_workspace_sandbox(Some(fence)),
        );
        let escalated = ToolCall {
            id: "call".to_owned(),
            name: "run_command".to_owned(),
            arguments: serde_json::json!({ "command": "printf hi > out.txt", "network": true })
                .to_string(),
        };
        let asked = registry.execute(&escalated).await;
        assert!(
            matches!(asked, Err(ToolError::ApprovalDenied(_))),
            "{asked:?}"
        );
        assert!(!root.join("out.txt").exists());
        assert!(traces.lock().unwrap().iter().any(|trace| {
            trace.source == ApprovalSource::User && trace.detail.contains("network fence")
        }));

        registry
            .execute(&command("printf hi > out.txt"))
            .await
            .expect("the same command without network runs inside the fence");
        assert_eq!(std::fs::read_to_string(root.join("out.txt")).unwrap(), "hi");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[tokio::test]
    async fn switching_the_shared_handle_changes_the_next_call() {
        let root = fixture("mode-switch");
        let registry = ToolRegistry::new(&root, ApprovalMode::Strict).expect("registry");
        let handle = registry.approval_mode_handle();
        assert!(matches!(
            registry.execute(&command("printf a > a.txt")).await,
            Err(ToolError::ApprovalDenied(_))
        ));
        handle.set(ApprovalMode::FullAccess);
        assert_eq!(registry.approval_mode(), ApprovalMode::FullAccess);
        registry
            .execute(&command("printf a > a.txt"))
            .await
            .expect("runs after switching to full access");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn shared_mode_handles_see_each_other() {
        let first = SharedApprovalMode::new(ApprovalMode::Smart);
        let second = first.clone();
        assert_eq!(second.set(ApprovalMode::FullAccess), ApprovalMode::Smart);
        assert_eq!(first.get(), ApprovalMode::FullAccess);
    }
}
