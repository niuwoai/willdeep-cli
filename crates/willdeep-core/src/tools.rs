use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::background::{
    BackgroundTaskKind, BackgroundTaskRegistry, BackgroundTaskStatus, TaskResult,
};
use crate::hooks::{HookEvent, HookPayload, HookRegistry};
use crate::judge::{JudgeRequest, JudgeVerdict, SafetyJudge};
use crate::safety::CommandSafety;
use crate::sandbox::{SandboxPolicy, SandboxSpec};
use crate::types::{ToolCall, ToolDefinition};
use crate::{McpRegistry, SkillCatalog};
mod artifacts;
mod ast_grep;
mod browser;
mod child_sessions;
mod command_approval;
mod completion_scope;
mod delegation;
mod detached_verification;
pub mod edit_display;
mod external_call;
mod file_changes;
mod file_search;
mod goal_evidence;
mod handoff;
mod host_tools;
mod integration_status;
mod lsp;
mod museterm_lease;
mod output;
mod peer_sessions;
mod plan_jobs;
mod schedules;
pub use schedules::ScheduleHost;
mod search;
pub mod show_image;
mod view_image;
pub use browser::BrowserConfig;
pub use file_changes::{read_workspace_artifact, read_workspace_preview};
pub use goal_evidence::{GoalEvidenceRecord, GoalEvidenceSource, GoalEvidenceStore};
pub use host_tools::{
    AgentDefinitionHost, ConfigurationHost, GroupConversationHost, PluginSettingsHost,
    WorkflowHost, WorkflowNotice,
};
pub use peer_sessions::{HostContextCommit, SessionCollaboration};
pub use search::{SearchBackend, SearchSettings};

const DEFAULT_MAX_RESULTS: usize = 60;
const MAX_RESULTS: usize = 200;
const DEFAULT_READ_BYTES: usize = 64 * 1024;
const MAX_READ_BYTES: usize = 256 * 1024;
const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 120;
const MAX_COMMAND_TIMEOUT_SECS: u64 = 600;
const DEFAULT_BACKGROUND_TIMEOUT_SECS: u64 = 600;
pub(crate) const MAX_BACKGROUND_TIMEOUT_SECS: u64 = 7200;
const PREVIEW_TIMEOUT_SECS: u64 = 600;
const MAX_COMMAND_OUTPUT_BYTES: usize = 128 * 1024;
const MAX_SUPERVISOR_REQUEST_BYTES: usize = 256 * 1024;
const BACKGROUND_SUPERVISOR_ENV: &str = "WILLDEEP_INTERNAL_BACKGROUND_SUPERVISOR";
const MAX_VERIFICATION_SUMMARY_BYTES: usize = 8 * 1024;
/// Ceiling on how many files one writing subagent may claim. Sixteen files
/// cover a bounded feature slice while keeping the write set reviewable; a
/// larger change should still be split by the parent.
const MAX_SUBAGENT_WRITE_TARGETS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandVerification {
    pub snapshot_id: Option<String>,
    /// 检查结束后复核到的快照：与起始快照不同说明这条命令运行期间工作区在变。
    /// 证据对两个快照都不成立，但这不是测试失败。
    pub observed_snapshot_id: Option<String>,
    pub command: String,
    pub exit_code: Option<i32>,
    pub status: VerificationStatus,
    pub summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    Passed,
    Failed,
    TimedOut,
    LaunchFailed,
    /// Cargo 在启动测试前明确拒绝了不存在的包选择器。保留尝试记录，
    /// 不产生通过证据，也不把拼错的命令变成永久检查义务。
    InvocationError,
    /// 退出码 0，但检查运行期间工作区变了（或结束后快照读不到），因此结果不能
    /// 当作原始文件的证据。这**不是**测试失败——另一个会话或进程可能正在写这
    /// 个工作区，也可能是检查自己改了受版本控制的文件。
    Invalidated,
}

type VerificationReporter =
    Arc<dyn Fn(CommandVerification, Option<[u8; 32]>, &str) -> Option<Diagnosis> + Send + Sync>;
type VerificationSnapshot = Arc<dyn Fn() -> Result<Option<String>, String> + Send + Sync>;
type VerificationStateProbe = Arc<dyn Fn() -> crate::VerificationState + Send + Sync>;
/// 拍下与 HEAD 不一致的路径及其内容指纹，并解析 Cargo 目标覆盖的工作区目录。
/// 任一材料缺失时，验证失效退回整库快照比较，不猜。
pub struct VerificationWorkspaceView {
    pub snapshot_id: Option<String>,
    pub dirty_fingerprints: Option<std::collections::BTreeMap<String, u64>>,
    /// Outer None means capture failed; inner None is an unborn repository HEAD.
    pub head: Option<Option<String>>,
    pub package_dirs: Option<std::collections::BTreeMap<String, Vec<String>>>,
}
type VerificationDirtyPaths = Arc<dyn Fn() -> VerificationWorkspaceView + Send + Sync>;

#[derive(Clone)]
pub struct WebToolConfig {
    pub some_im_base_url: String,
    pub api_key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    AllowOnce,
    AllowTask,
    Deny,
    AlwaysAllow,
}

#[derive(Clone, Debug)]
pub struct UserQuestion {
    pub question: String,
    pub options: Vec<String>,
    pub multi_select: bool,
}

#[async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, description: &str, always_allow_available: bool) -> ApprovalDecision;

    /// Presentation hint from a trusted tool policy, not part of the human approval itself.
    async fn approve_with_review(
        &self,
        description: &str,
        always_allow_available: bool,
        _allow_delayed_review: bool,
    ) -> ApprovalDecision {
        self.approve(description, always_allow_available).await
    }

    /// New clients may offer a scoped choice. Old approvers keep their current UI.
    async fn approve_with_scope(
        &self,
        description: &str,
        always_allow_available: bool,
        allow_delayed_review: bool,
        _task_allow_available: bool,
    ) -> ApprovalDecision {
        self.approve_with_review(description, always_allow_available, allow_delayed_review)
            .await
    }

    async fn ask_user(&self, _question: UserQuestion) -> Option<String> {
        None
    }
}

struct DenyApprover;

#[async_trait]
impl Approver for DenyApprover {
    async fn approve(&self, _description: &str, _always_allow_available: bool) -> ApprovalDecision {
        ApprovalDecision::Deny
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// The host withdrew an uncommitted result wake. This is a skipped turn,
    /// not a provider/tool failure or an operator stop request.
    #[error("host result wake no longer has an eligible notification")]
    HostContextRevoked,
    #[error("unknown tool: {0}")]
    UnknownTool(String),
    #[error("invalid arguments for {tool}: {source}")]
    InvalidArguments {
        tool: String,
        source: serde_json::Error,
    },
    #[error("path escapes the workspace: {0}")]
    OutsideWorkspace(String),
    #[error("approval denied: {0}")]
    ApprovalDenied(String),
    #[error("read-only Workspace policy blocks tool: {0}")]
    ReadOnlyPolicy(String),
    #[error("workspace verification degraded (read-only mode) blocks tool `{tool}`: {reason}")]
    VerificationDegraded { tool: String, reason: String },
    /// 被生命周期 hook 拦下。理由由 hook 的 stderr 提供，已点名是哪一条。
    #[error("{0}")]
    HookDenied(String),
    #[error("file already exists: {0}")]
    FileAlreadyExists(String),
    #[error("exact edit text was not found in {0}")]
    EditTextNotFound(String),
    #[error(
        "exact edit text appears {count} times in {path}; provide more context or set replace_all"
    )]
    EditTextNotUnique { path: String, count: usize },
    #[error("old_string and new_string must differ")]
    IdenticalEdit,
    #[error(
        "file changed since the expected version in {path}: expected {expected}, found {actual}; read the file again before editing"
    )]
    EditConflict {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("read the file before editing or supply expected_version: {0}")]
    ReadRequired(String),
    #[error("file change operation failed: {0}")]
    FileChange(String),
    #[error("language server operation failed: {0}")]
    LanguageServer(String),
    #[error("invalid regular expression: {0}")]
    InvalidRegex(String),
    #[error("invalid filename glob: {0}")]
    InvalidGlob(String),
    #[error("filesystem operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid image: {0}")]
    InvalidImage(String),
    #[error("command timed out after {seconds} seconds\n{output}")]
    CommandTimeout { seconds: u64, output: String },
    #[error("network operation failed: {0}")]
    Network(String),
    #[error("POST outcome uncertain: {0}")]
    PostOutcomeUnknown(String),
    #[error(transparent)]
    Skill(#[from] crate::skills::SkillError),
    #[error(transparent)]
    Mcp(#[from] crate::mcp::McpError),
}

impl ToolError {
    /// 稳定的错误类别，给反馈账本用：只说是哪一类错，不带路径、参数或输出。
    pub fn class(&self) -> &'static str {
        match self {
            Self::HostContextRevoked => "host_context_revoked",
            Self::UnknownTool(_) => "unknown_tool",
            Self::InvalidArguments { .. } => "invalid_arguments",
            Self::OutsideWorkspace(_) => "outside_workspace",
            Self::ApprovalDenied(_) => "approval_denied",
            Self::ReadOnlyPolicy(_) => "read_only_policy",
            Self::VerificationDegraded { .. } => "verification_degraded",
            Self::HookDenied(_) => "hook_denied",
            Self::FileAlreadyExists(_) => "file_already_exists",
            Self::EditTextNotFound(_) => "edit_text_not_found",
            Self::EditTextNotUnique { .. } => "edit_text_not_unique",
            Self::IdenticalEdit => "identical_edit",
            Self::EditConflict { .. } => "edit_conflict",
            Self::ReadRequired(_) => "read_required",
            Self::FileChange(_) => "file_change",
            Self::LanguageServer(_) => "language_server",
            Self::InvalidRegex(_) => "invalid_regex",
            Self::InvalidGlob(_) => "invalid_glob",
            Self::Io(_) => "io",
            Self::InvalidImage(_) => "invalid_image",
            Self::CommandTimeout { .. } => "command_timeout",
            Self::Network(_) | Self::PostOutcomeUnknown(_) => "network",
            Self::Skill(_) => "skill",
            Self::Mcp(_) => "mcp",
        }
    }
}

/// 一次工具执行的结果。
///
/// 纯文本工具保持 `attachments` 为空，出站载荷与扩展前逐字节一致；只有
/// `view_image` 这类显式声明多模态能力的只读工具才会附带受控图片。附件在
/// Agent 侧写入对应的 `role=tool` 消息，由 Provider 适配器转成原生视觉载荷。
pub use output::ToolOutput;

pub struct ToolRegistry {
    host_services: host_tools::HostServices,
    artifact_sink: Option<Arc<artifacts::Sink>>,
    session_collaboration: Option<Arc<dyn SessionCollaboration>>,
    completion_contract: Option<CompletionContract>,
    execution_deadline: Mutex<Option<tokio::time::Instant>>,
    file_changes: file_changes::FileChangeState,
    lsp: lsp::LspManager,
    browser: browser::BrowserManager,
    search: SearchSettings,
    goal_evidence: Arc<GoalEvidenceStore>,
    workspace: PathBuf,
    approval_mode: SharedApprovalMode,
    delegation_read_only: bool,
    /// 子 Agent 专用：父会话的档位句柄。父会话处于 `full-access` 时，本注册表也按
    /// `full-access` 判定（实时跟随，切回即失效）；其余档位用本工种自己的档位。
    parent_approval_mode: Option<SharedApprovalMode>,
    approver: Arc<dyn Approver>,
    skills: Arc<SkillCatalog>,
    mcp: Arc<McpRegistry>,
    /// Optional server allowlist for a scoped worker. `None` keeps every server.
    mcp_allowlist: Option<Arc<BTreeSet<String>>>,
    /// Per-registry MuseTerm terminal lease renewal and safe recovery manager.
    museterm_leases: museterm_lease::LeaseManager,
    /// 已启用、已审批插件的声明工具（`contributes.tools`）。它们直接进每回合工具表，
    /// 名字带插件前缀，模型像调内置工具一样调。见 [`crate::plugin::declared_tools`]。
    declared_tools: Option<Arc<dyn crate::plugin::DeclaredToolSource>>,
    web: Option<WebToolConfig>,
    background: Arc<BackgroundTaskRegistry>,
    /// 脱离父进程的后台作业。挂上它之后，显式 `run_in_background` 的命令不再
    /// 随 Harness 一起死：升级、重启、退出都不影响，回来按记录取结果。
    detached_jobs: Option<Arc<crate::detached_job::DetachedJobStore>>,
    detached_verifications: Arc<detached_verification::Tracker>,
    allowed_tools: Option<HashSet<String>>,
    /// Every path a subagent is allowed to write. `None` means the registry
    /// is not write-scoped at all (the main agent); a set means writes are
    /// confined to exactly these canonical paths. The single-file `editor`
    /// profile is the set-of-one special case — one gate, not two.
    write_targets: Option<BTreeSet<PathBuf>>,
    read_only_git_shell: bool,
    /// Exact command lines a write-scoped worker may run. `None` leaves
    /// `run_command` under the ordinary approval chain; a set means only
    /// these literal commands (its verifier) are runnable at all.
    command_allowlist: Option<HashSet<String>>,
    /// Child-worker shell policy: static safe commands pass, the ambiguous
    /// middle goes to the AI judge, and denial/unavailability is returned to
    /// the parent instead of trying to show UI from the child context.
    reviewed_subagent_shell: bool,
    /// Commands authorized verbatim by the parent after a human approval.
    /// Nothing derived from or decorated around these strings is authorized.
    preapproved_commands: Mutex<BTreeMap<String, bool>>,
    /// Byte cap on tool payloads handed back to the model. `None` keeps the
    /// per-tool defaults the main agent has always used; `Some` is the
    /// small-context worker budget — a 128 KB test log would eat a 32K
    /// window whole, and so would one 256 KB file read.
    tool_output_limit: Option<usize>,
    /// Append a delegation hint when a test/build command fails. Only the
    /// main agent gets these — a subagent cannot spawn anything, so the hint
    /// would be an instruction it has no way to follow.
    delegation_hints: bool,
    always_allowed: Arc<Mutex<HashSet<String>>>,
    always_allow_path: Option<PathBuf>,
    verification_reporter: Option<VerificationReporter>,
    verification_snapshot: Option<VerificationSnapshot>,
    verification_probe: Option<VerificationStateProbe>,
    verification_state: Arc<std::sync::RwLock<Option<crate::VerificationState>>>,
    verification_write_override: Arc<std::sync::atomic::AtomicBool>,
    verification_dirty_paths: Option<VerificationDirtyPaths>,
    verification_records: Arc<Mutex<verification::EvidenceRecords>>,
    safety_judge: Option<Arc<dyn SafetyJudge>>,
    task_context: Arc<Mutex<String>>,
    approval_reporter: Option<ApprovalReporter>,
    /// OS 级写入围栏。默认 `Off`：审批闸门判的是「模型请求做什么」，这一层
    /// 判的是「进程实际能做什么」，两者互补而不互替。
    sandbox: SandboxSpec,
    /// `workspace-write` 档单独使用的围栏；见 [`ToolRegistry::effective_sandbox`]。
    workspace_sandbox: Option<SandboxSpec>,
    monitors: Option<monitor::MonitorEventSink>,
    /// 共享黑板与本注册表的署名，见 [`crate::board`]。
    board: Option<(Arc<crate::board::Board>, String)>,
    /// 生命周期挂钩。默认空：没配 hook 的用户不该为此付任何成本。
    hooks: HookRegistry,
    /// 只用于 hook 事件的溯源字段，不参与任何判定。
    session_id: Option<String>,
    output_store: crate::tool_output::ToolOutputStore,
}

impl ToolRegistry {
    pub fn with_completion_contract(
        mut self,
        contract: CompletionContract,
    ) -> Result<Self, String> {
        contract.validate()?;
        self.completion_contract = Some(contract);
        Ok(self)
    }

    pub(crate) fn completion_patch_baseline(
        &self,
    ) -> Result<Option<std::collections::BTreeMap<String, [u8; 32]>>, ToolError> {
        self.completion_contract
            .as_ref()
            .map(|c| c.capture(&self.workspace).map_err(ToolError::HookDenied))
            .transpose()
    }

    pub(crate) fn completion_contract_prompt(&self) -> String {
        self.completion_contract.as_ref().map_or_else(String::new, |contract| format!("[completion-patch-contract] Required current-task implementation changes and protected existing files: {}. These are path constraints, not execution permission. Worker worktrees and pre-existing dirty files do not satisfy parent requirements; integrate explicitly and verify the final parent snapshot.", serde_json::json!(contract)))
    }

    pub(crate) fn completion_patch_evidence(
        &self,
    ) -> Result<Option<crate::checkpoint::CompletionPatchEvidence>, ToolError> {
        Ok(self
            .completion_contract
            .as_ref()
            .zip(self.completion_patch_baseline()?)
            .map(
                |(contract, baseline)| crate::checkpoint::CompletionPatchEvidence {
                    workspace: self.workspace.clone(),
                    contract: contract.clone(),
                    baseline,
                },
            ))
    }

    pub(crate) fn completion_patch_feedback(
        &self,
        baseline: Option<&std::collections::BTreeMap<String, [u8; 32]>>,
    ) -> Option<String> {
        let contract = self.completion_contract.as_ref()?;
        let Some(baseline) = baseline else {
            return Some(
                "Completion contract baseline unavailable; completion cannot be verified.".into(),
            );
        };
        match contract.capture(&self.workspace) {
            Ok(current) => contract.feedback(baseline, &current),
            Err(error) => Some(error),
        }
    }
    pub(crate) fn set_execution_deadline(&self, deadline: Option<tokio::time::Instant>) {
        *self
            .execution_deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = deadline;
    }

    pub(crate) fn remaining_execution_time(&self) -> Option<std::time::Duration> {
        self.execution_deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|d| d.saturating_duration_since(tokio::time::Instant::now()))
    }
    pub fn new(
        workspace: impl AsRef<Path>,
        approval_mode: ApprovalMode,
    ) -> Result<Self, ToolError> {
        let workspace = workspace.as_ref().canonicalize()?;
        if !workspace.is_dir() {
            return Err(ToolError::Io(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                "workspace is not a directory",
            )));
        }
        Ok(Self {
            host_services: host_tools::HostServices::default(),
            artifact_sink: None,
            session_collaboration: None,
            delegation_read_only: false,
            completion_contract: None,
            execution_deadline: Mutex::new(None),
            file_changes: file_changes::FileChangeState::default(),
            lsp: lsp::LspManager::default(),
            browser: browser::BrowserManager::default(),
            search: SearchSettings::default(),
            goal_evidence: Arc::new(GoalEvidenceStore::default()),
            output_store: crate::tool_output::ToolOutputStore::new(
                &std::env::temp_dir().join("willdeep-tool-outputs"),
                &workspace,
            ),
            workspace,
            approval_mode: SharedApprovalMode::new(approval_mode),
            parent_approval_mode: None,
            approver: Arc::new(DenyApprover),
            skills: Arc::new(SkillCatalog::default()),
            mcp: Arc::new(McpRegistry::default()),
            mcp_allowlist: None,
            museterm_leases: museterm_lease::LeaseManager::default(),
            declared_tools: None,
            web: None,
            background: Arc::new(BackgroundTaskRegistry::default()),
            allowed_tools: None,
            write_targets: None,
            detached_jobs: None,
            detached_verifications: Arc::new(detached_verification::Tracker::default()),
            read_only_git_shell: false,
            command_allowlist: None,
            reviewed_subagent_shell: false,
            preapproved_commands: Mutex::default(),
            tool_output_limit: None,
            delegation_hints: false,
            always_allowed: Arc::new(Mutex::new(HashSet::new())),
            always_allow_path: None,
            verification_reporter: None,
            verification_snapshot: None,
            verification_probe: None,
            verification_state: Arc::new(std::sync::RwLock::new(None)),
            verification_write_override: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            verification_dirty_paths: None,
            verification_records: Arc::new(Mutex::new(verification::EvidenceRecords::default())),
            safety_judge: None,
            task_context: Arc::new(Mutex::new(String::new())),
            approval_reporter: None,
            sandbox: SandboxSpec::new(SandboxPolicy::Off, []),
            workspace_sandbox: None,
            hooks: HookRegistry::default(),
            session_id: None,
            monitors: None,
            board: None,
        }
        // Completion evidence belongs to the executor, even when its caller
        // does not subscribe to external verification reports.
        .with_verification_reporter(|_| {}))
    }

    /// 注册生命周期挂钩。与审批闸门是两回事：闸门问的是用户，hook 问的是
    /// 用户**事先配好的程序**——审计留痕和 CI 门禁要的是后者。
    pub fn with_hooks(mut self, hooks: HookRegistry) -> Self {
        if !self.delegation_read_only {
            self.hooks = hooks;
        }
        self
    }

    pub(crate) async fn fire_agent_hook(
        &self,
        event: HookEvent,
        outcome: Option<&str>,
    ) -> crate::hooks::HookOutcome {
        if self.delegation_read_only || !self.hooks.has_event(event) {
            return crate::hooks::HookOutcome::Allow;
        }
        let mut payload = HookPayload::new(event).with_session(
            self.session_id.clone(),
            Some(self.workspace.display().to_string()),
        );
        if let Some(outcome) = outcome {
            payload = payload.with_outcome(outcome);
        }
        self.hooks.fire(event, &payload).await
    }

    pub(crate) fn allows_parallel_read(&self, call: &ToolCall) -> bool {
        self.hooks.is_empty()
            && matches!(
                call.name.as_str(),
                "read_file"
                    | "view_image"
                    | "list_directory"
                    | "search_files"
                    | "grep_files"
                    | "read_tool_output"
            )
    }

    /// 带上会话标识，hook 的审计记录里才对得上是哪一次会话。
    pub fn with_session_id(mut self, session_id: Option<String>) -> Self {
        self.session_id = session_id;
        self.goal_evidence
            .bind_scope(self.session_id.as_deref(), &self.workspace);
        self
    }

    fn hook_payload(&self, event: HookEvent, call: &ToolCall) -> HookPayload {
        HookPayload::new(event)
            .with_tool(call.name.clone(), &call.arguments)
            .with_session(
                self.session_id.clone(),
                Some(self.workspace.display().to_string()),
            )
    }

    /// 套上 OS 级写入围栏。不传等于不套——这一层是加固，不是前提，
    /// 关掉它其余三道闸门照常工作。
    pub fn with_sandbox(mut self, sandbox: SandboxSpec) -> Self {
        self.sandbox = sandbox;
        self
    }

    /// Attach the AI judge consulted for commands the static classifier
    /// cannot decide. Without one, those commands go straight to the user.
    pub fn with_safety_judge(mut self, judge: Arc<dyn SafetyJudge>) -> Self {
        self.safety_judge = Some(judge);
        self
    }

    /// Observe every automatic approval decision (static allow, judge
    /// allow, escalation to the user) so the UI can explain itself.
    pub fn with_approval_reporter<F>(mut self, reporter: F) -> Self
    where
        F: Fn(ApprovalTrace) + Send + Sync + 'static,
    {
        self.approval_reporter = Some(Arc::new(reporter));
        self
    }

    /// The operator's current goal, handed to the judge as inert context.
    /// Set once per user turn; never used to widen a static rule.
    pub fn set_task_context(&self, value: &str) {
        let mut context = self.task_context.lock().expect("task context");
        context.clear();
        context.push_str(value.trim());
    }

    pub fn with_approver(mut self, approver: Arc<dyn Approver>) -> Self {
        self.approver = approver;
        self
    }

    pub fn with_skills(mut self, skills: Arc<SkillCatalog>) -> Self {
        self.skills = skills;
        self
    }
    /// 让显式后台命令脱离父进程，结果落盘。
    pub fn with_detached_jobs(mut self, store: Arc<crate::detached_job::DetachedJobStore>) -> Self {
        self.detached_jobs = Some(store);
        self
    }

    pub fn with_mcp(mut self, mcp: Arc<McpRegistry>) -> Self {
        self.mcp = mcp;
        self.mcp_allowlist = None;
        self
    }

    /// Attach the MCP gateway with a server allowlist. Workers use this so a
    /// generalist can be limited to the servers the parent selected.
    pub fn with_mcp_scoped(
        mut self,
        mcp: Arc<McpRegistry>,
        allowlist: Option<Arc<BTreeSet<String>>>,
    ) -> Self {
        self.mcp = mcp;
        self.mcp_allowlist = allowlist;
        self
    }
    /// 挂插件声明工具源：已启用、已审批插件的声明工具进每回合工具表。
    pub fn with_plugin_declared_tools(
        mut self,
        source: Arc<dyn crate::plugin::DeclaredToolSource>,
    ) -> Self {
        if !self.delegation_read_only {
            self.declared_tools = Some(source);
        }
        self
    }

    /// `None` 直接跳过：让调用方把「要不要挂」的判定留在外面（如没构造出来）。
    pub fn with_plugin_declared_tools_opt(
        mut self,
        source: Option<Arc<dyn crate::plugin::DeclaredToolSource>>,
    ) -> Self {
        if let Some(source) = source
            && !self.delegation_read_only
        {
            self.declared_tools = Some(source);
        }
        self
    }
    pub fn with_web_tools(mut self, config: Option<WebToolConfig>) -> Self {
        self.web = config;
        self
    }
    pub fn with_background_tasks(mut self, registry: Arc<BackgroundTaskRegistry>) -> Self {
        self.background = registry;
        self
    }
    pub fn with_verification_reporter<F>(mut self, reporter: F) -> Self
    where
        F: Fn(CommandVerification) + Send + Sync + 'static,
    {
        let records = self.verification_records.clone();
        let workspace = self.workspace.clone();
        self.verification_reporter = Some(Arc::new(move |record, scope, output| {
            let signal = verification::diagnosis::parse(&record, &workspace, output);
            let mut records = records.lock().unwrap_or_else(|error| error.into_inner());
            let diagnosis = records.diagnoses.observe(&record, signal);
            records.record_with_scope(record.clone(), scope);
            drop(records);
            reporter(record);
            diagnosis
        }));
        self
    }
    pub fn with_verification_snapshot<F>(self, capture: F) -> Self
    where
        F: Fn() -> Option<String> + Send + Sync + 'static,
    {
        self.with_fallible_verification_snapshot(move || Ok(capture()))
    }
    /// `Ok(None)` means snapshots are unsupported; `Err` means capture failed.
    pub fn with_fallible_verification_snapshot<F>(mut self, capture: F) -> Self
    where
        F: Fn() -> Result<Option<String>, String> + Send + Sync + 'static,
    {
        let capture: VerificationSnapshot = Arc::new(capture);
        let probe_capture = capture.clone();
        self.verification_snapshot = Some(capture);
        self.verification_probe = Some(Arc::new(move || {
            crate::VerificationState::from_legacy_result(probe_capture())
        }));
        self.goal_evidence
            .set_snapshot(self.verification_snapshot.clone());
        self
    }
    /// 列出当前快照里与 HEAD 不一致的路径，以及 cargo 目标名到目录的映射。
    /// 验证失效据此收窄：命令覆盖不到的文件变了，不把一次退出码 0 的检查判成
    /// 失效。不接时维持整库快照比较。
    pub fn with_verification_dirty_paths<F>(mut self, list: F) -> Self
    where
        F: Fn() -> VerificationWorkspaceView + Send + Sync + 'static,
    {
        self.verification_dirty_paths = Some(Arc::new(list));
        self
    }
    pub fn with_always_allow_store(mut self, path: PathBuf) -> Result<Self, ToolError> {
        // Loading and credential pruning use the same file transaction as additions.
        let rules = Self::load_always_allowed(&path)?;
        self.always_allowed = Arc::new(Mutex::new(rules));
        self.always_allow_path = Some(path);
        Ok(self)
    }
    pub fn with_allowed_tools(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.allowed_tools = Some(names.into_iter().collect());
        self
    }
    /// Confine writes to exactly these files.
    ///
    /// The targets are canonicalized here because the check they feed compares
    /// them against a canonicalized edit path. One symlinked component
    /// anywhere above the workspace — `/tmp`, `/var` on macOS, a symlinked
    /// checkout — and the two spellings never match: every edit the worker
    /// sends is refused as "outside the workspace" even though the file is
    /// the approved one, and the refusal names a path identical to the one it
    /// just asked for. A worker cannot argue its way out of that, so it burns
    /// its whole turn budget re-sending a correct patch.
    pub fn with_write_targets(mut self, targets: Option<BTreeSet<PathBuf>>) -> Self {
        self.write_targets = targets.map(|targets| {
            targets
                .into_iter()
                .map(|target| target.canonicalize().unwrap_or(target))
                .collect()
        });
        self
    }

    /// Allow read-only `git` and nothing else.
    ///
    /// The regression-archaeology trade has to compose its own queries —
    /// `git log -p`, `git show <sha>`, `git diff <a> <b>` — so a literal
    /// allowlist cannot express what it needs, and the fixed git tools cannot
    /// compare two commits at all. The rule is therefore a shape: the command
    /// head must be `git`, and it must still pass the same static read-only
    /// classification as any other command. Nothing else runs, and there is
    /// no judge to appeal to.
    pub fn with_read_only_git_shell(mut self, enabled: bool) -> Self {
        self.read_only_git_shell = enabled;
        self
    }

    /// Confine `run_command` to exactly these literal command lines.
    pub fn with_command_allowlist(mut self, commands: Option<HashSet<String>>) -> Self {
        self.command_allowlist = commands;
        self
    }

    pub fn with_reviewed_subagent_shell(mut self, enabled: bool) -> Self {
        self.reviewed_subagent_shell = enabled;
        self
    }

    pub fn with_preapproved_commands(mut self, commands: impl IntoIterator<Item = String>) -> Self {
        self.preapproved_commands = Mutex::new(
            commands
                .into_iter()
                .map(|command| command.trim().to_owned())
                .filter(|command| !command.is_empty())
                .map(|command| (command, true))
                .collect(),
        );
        self
    }

    /// Cap every tool payload this registry returns. Values below 1 KB are
    /// raised to 1 KB: a cap that truncates the failing assertion itself
    /// defeats the point of showing the output at all.
    pub fn with_tool_output_limit(mut self, limit: usize) -> Self {
        self.tool_output_limit = Some(limit.clamp(1_024, MAX_COMMAND_OUTPUT_BYTES));
        self
    }

    fn command_output_limit(&self) -> usize {
        self.tool_output_limit.unwrap_or(MAX_COMMAND_OUTPUT_BYTES)
    }

    fn read_bytes_limit(&self) -> usize {
        self.tool_output_limit.unwrap_or(MAX_READ_BYTES)
    }

    /// Append the "this failure is delegable" hint to failing test/build
    /// commands. Main agent only.
    pub fn with_delegation_hints(mut self, enabled: bool) -> Self {
        self.delegation_hints = enabled;
        self
    }

    /// Resolve a subagent's declared write scope before it starts. Existing
    /// files are canonicalized and new files keep their validated workspace
    /// path. Smart/workspace-write mode inherits the main Agent's normal
    /// workspace write permission; strict mode still presents the whole set
    /// on one approval card.
    pub async fn approve_subagent_write_set(
        &self,
        requested: &[String],
    ) -> Result<BTreeSet<PathBuf>, ToolError> {
        if let Some(reason) = self.verification_write_blocked_reason() {
            return Err(ToolError::VerificationDegraded {
                tool: "spawn_agent".to_owned(),
                reason,
            });
        }
        if self.approval_mode() == ApprovalMode::ReadOnly {
            return Err(ToolError::ReadOnlyPolicy("writing subagent".to_owned()));
        }
        if requested.is_empty() {
            return Err(ToolError::OutsideWorkspace(
                "a writing subagent needs at least one target file".to_owned(),
            ));
        }
        if requested.len() > MAX_SUBAGENT_WRITE_TARGETS {
            return Err(ToolError::OutsideWorkspace(format!(
                "a writing subagent may claim at most {MAX_SUBAGENT_WRITE_TARGETS} files, got {}",
                requested.len()
            )));
        }
        let mut targets = BTreeSet::new();
        for path in requested {
            let candidate = self.workspace.join(path);
            let target = if candidate.exists() {
                let target = self.resolve_existing(path)?;
                if !target.is_file() {
                    return Err(ToolError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("subagent write target is not a file: {path}"),
                    )));
                }
                target
            } else {
                self.resolve_new(path)?
            };
            targets.insert(target);
        }
        let listing = targets
            .iter()
            .map(|target| format!("  - {}", display_relative(&self.workspace, target)))
            .collect::<Vec<_>>()
            .join("\n");
        self.require_approval(
            &format!(
                "allow subagent to modify exactly these {} file(s):\n{listing}",
                targets.len()
            ),
            true,
        )
        .await?;
        Ok(targets)
    }

    /// Ask the human about one exact command a child could not authorize by
    /// static policy or AI review. The returned string is the capability:
    /// the child accepts only a byte-for-byte match after trimming the outer
    /// whitespace, and receives no remembered or wildcard authority.
    pub async fn approve_subagent_command(&self, command: &str) -> Result<String, ToolError> {
        crate::subagent::check_external_command(command)?;
        if let Some(reason) = self.verification_write_blocked_reason() {
            return Err(ToolError::VerificationDegraded {
                tool: "spawn_agent".to_owned(),
                reason,
            });
        }
        if self.approval_mode() == ApprovalMode::ReadOnly {
            return Err(ToolError::ReadOnlyPolicy(
                "subagent target_command".to_owned(),
            ));
        }
        let command = command.trim();
        if command.is_empty()
            || command.len() > 16 * 1024
            || command
                .chars()
                .any(|character| character == '\0' || matches!(character, '\n' | '\r'))
        {
            return Err(ToolError::ApprovalDenied(
                "target_command must contain 1 to 16384 bytes on one line".to_owned(),
            ));
        }
        let action =
            format!("allow ops_runner subagent to run this exact command once:\n{command}");
        // 完全访问仅豁免可静态确定范围的项目/临时目录清理。
        let destructive = crate::safety::classify(command) == CommandSafety::AlwaysDangerous
            && !crate::safety::allows_full_access_removal(command, &self.workspace);
        if destructive || !self.allowed_by_full_access(&action) {
            self.require_approval(&action, false).await?;
        }
        Ok(command.to_owned())
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub fn with_output_store(mut self, root: &Path) -> Self {
        self.output_store = crate::tool_output::ToolOutputStore::new(root, &self.workspace);
        self
    }

    pub(crate) fn archive_output(&self, text: &str) -> Result<String, ToolError> {
        Ok(self.output_store.save(text)?)
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        let mut tools = vec![
            definition(
                "read_tool_output",
                "Read a page of an archived tool result by its opaque id. Offsets and limits count Unicode characters; maximum 8000 characters per page.",
                json!({"type":"object","properties":{"id":{"type":"string"},"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":8000}},"required":["id"],"additionalProperties":false}),
            ),
            definition(
                "list_skills",
                "List installed WillDeep/Codex-compatible skills. Read a relevant skill before applying it.",
                json!({"type":"object","properties":{"query":{"type":"string"}},"additionalProperties":false}),
            ),
            definition(
                "read_skill",
                "Read an installed SKILL.md or a safe resource inside that skill directory.",
                json!({"type":"object","properties":{"name":{"type":"string"},"resource":{"type":"string"}},"required":["name"],"additionalProperties":false}),
            ),
            definition(
                "search_files",
                "Search workspace files for a literal text query and return matching lines with paths and line numbers. Read-only.",
                json!({
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "Literal text, or in map mode a symbol, exact message or relative path:line[:column]."},
                        "mode": {"type":"string","enum":["literal","map"],"description":"Default literal is case-insensitive. Map returns likely definitions, callers and tests in source code (case-sensitive, default 12, max 24). Links are heuristic."},
                        "max_results": {"type": "integer", "description": "Maximum matches. Defaults to 60, capped at 200."}
                    },
                    "required": ["query"], "additionalProperties": false
                }),
            ),
            definition(
                "grep_files",
                "Search workspace files with a regular expression and return matching lines with paths and line numbers. Read-only.",
                json!({
                    "type": "object",
                    "properties": {
                        "pattern": {"type": "string", "description": "Regular expression pattern."},
                        "path": {"type": "string", "description": "Optional workspace-relative directory."},
                        "include": {"type": "string", "description": "Optional filename glob such as *.rs."},
                        "case_sensitive": {"type": "boolean", "description": "Defaults to false."},
                        "max_results": {"type": "integer", "description": "Defaults to 60, capped at 200."}
                    },
                    "required": ["pattern"], "additionalProperties": false
                }),
            ),
            definition(
                "read_file",
                "Read a UTF-8 text file inside the workspace. Returns its whole-file SHA-256 version, line-numbered content and a continuation hint when truncated. Records the version as the baseline for subsequent edits.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Workspace-relative path."},
                        "offset": {"type": "integer", "minimum": 1, "description": "1-based starting line."},
                        "limit": {"type": "integer", "minimum": 1, "description": "Maximum lines."},
                        "max_bytes": {"type": "integer", "minimum": 1, "description": "Budget for numbered content, excluding version and continuation metadata. Defaults to 64KB, capped at 256KB."}
                    },
                    "required": ["path"], "additionalProperties": false
                }),
            ),
            view_image::definition(),
            show_image::definition(),
            definition(
                "list_directory",
                "List the immediate entries of a workspace directory with their type. Read-only.",
                json!({
                    "type": "object",
                    "properties": {"path": {"type": "string", "description": "Empty means workspace root."}},
                    "additionalProperties": false
                }),
            ),
            definition(
                "git_status",
                "Return the current Git branch and porcelain status for the workspace. Read-only.",
                json!({"type": "object", "properties": {}, "additionalProperties": false}),
            ),
            definition(
                "git_diff",
                "Return the workspace diff, optionally for one path. Read-only.",
                json!({"type":"object","properties":{"path":{"type":"string"},"staged":{"type":"boolean"},"stat_only":{"type":"boolean"}},"additionalProperties":false}),
            ),
            definition(
                "git_log",
                "Return bounded commit history, optionally restricted to one workspace path. Read-only.",
                json!({"type":"object","properties":{"path":{"type":"string"},"max_count":{"type":"integer","minimum":1,"maximum":100},"author":{"type":"string"},"since":{"type":"string","description":"Git date expression such as 2 weeks ago or 2026-01-01."}},"additionalProperties":false}),
            ),
            definition(
                "git_blame",
                "Return bounded line attribution for one workspace file. Read-only.",
                json!({"type":"object","properties":{"path":{"type":"string"},"start_line":{"type":"integer","minimum":1},"end_line":{"type":"integer","minimum":1}},"required":["path"],"additionalProperties":false}),
            ),
            definition(
                "list_worktrees",
                "List Git worktrees with path, HEAD, branch, detached and prunable state. Read-only.",
                json!({"type":"object","properties":{},"additionalProperties":false}),
            ),
            definition(
                "workspace_verification_status",
                "Inspect workspace Git verification status, broken worktrees, nested repository anomalies, and active capability restrictions. Set recheck=true after repairing Git issues to refresh verification in the current session. When Git verification is degraded and the user explicitly asks you to clean up, repair the workspace, or temporarily proceed with edits/commands anyway, set request_temporary_write=true with a brief reason to prompt the user for explicit interactive confirmation (verified completion stays disabled until Git verification recovers). Set revoke_temporary_write=true to return to read-only degraded mode.",
                json!({
                    "type": "object",
                    "properties": {
                        "recheck": {"type": "boolean", "description": "When true, re-probe the workspace Git verification snapshot immediately."},
                        "request_temporary_write": {"type": "boolean", "description": "When true while degraded, ask the user for interactive confirmation to temporarily unlock write and command tools in this session."},
                        "revoke_temporary_write": {"type": "boolean", "description": "When true, revoke an active temporary write override and return to read-only degraded mode."},
                        "reason": {"type": "string", "description": "Brief user-requested reason shown in the interactive confirmation prompt when request_temporary_write is true."}
                    },
                    "additionalProperties": false
                }),
            ),
            definition(
                "create_worktree",
                "Create a Git worktree for a new branch under ~/.willdeep/worktrees. Requires approval.",
                json!({"type":"object","properties":{"branch":{"type":"string"}},"required":["branch"],"additionalProperties":false}),
            ),
            definition(
                "get_job_output",
                "Read status and recent output of a background job or subagent (default 200 lines; full log at output_path). Set wait_seconds (0-60) to wait instead of polling.",
                json!({"type":"object","properties":{"job_id":{"type":"string"},"tail_lines":{"type":"integer","minimum":1,"maximum":2000},"wait_seconds":{"type":"integer","minimum":0,"maximum":60}},"required":["job_id"],"additionalProperties":false}),
            ),
            definition(
                "kill_job",
                "Request cancellation of a running background shell job or subagent.",
                json!({"type":"object","properties":{"job_id":{"type":"string"}},"required":["job_id"],"additionalProperties":false}),
            ),
            definition(
                "list_agent_recoveries",
                "List saved foreground children owned by this parent session, including completed reports. Use after an interrupted spawn_agent instead of starting a replacement. Follow next_after_id to retrieve later pages.",
                json!({"type":"object","properties":{"after_id":{"type":"string","format":"uuid"}},"additionalProperties":false}),
            ),
            definition(
                "resume_agent",
                "Resume a saved foreground child from list_agent_recoveries using its original task, approved files and worktree. Accepts no task or permission overrides. If a completed report was saved, return it without repeating tools or verification. Cannot start a new child or resume another parent's child.",
                json!({"type":"object","properties":{"agent_id":{"type":"string","format":"uuid"}},"required":["agent_id"],"additionalProperties":false}),
            ),
            definition(
                "spawn_agent",
                format!(
                    "Delegate a self-contained task to an isolated child. {} Expert requires a runtime-validated escalation ticket after smaller tiers were attempted. Children cannot spawn agents or show approval UI. Commands use static safety rules, then AI review for non-sensitive ambiguity; declined commands can be returned to the parent for exact target_command approval. Pass task with known facts, read/write files and a verifier. Dispatch runs in the background by default. An accepted handle is not a finished report. Continue independent work or use await_agents when the result is needed; reports not collected there arrive asynchronously. Set run_in_background=false only when a blocking report is required. For parallel work use disjoint write files; the shared team scheduler defaults to 8 concurrent workers. Parallel workers share findings through the session's board (board_post / board_read). Every report ends with a runtime <worker-facts> block (verdict, files actually written, tool failures); trust it over the worker's own claims.",
                    crate::subagent::public_trade_contract()
                ),
                json!({"type":"object","properties":{
                    "prompt":{"type":"string","description":"Free-text instruction. Still required when `task` is present; keep it to what the packet does not already say."},
                    "label":{"type":"string"},
                    "profile":{"type":"string","description":"Built-in responsibility or installed specialist definition_id. Use agent_library_read to discover current user/ or official/ ids. Independent of worker_tier; runtime validates the current catalog."},
                    "executor":{"type":"string","enum":["claude","codex","agy"],"description":"Optional built-in external executor for this worker. When global [external_agents] sets an installed executor to auto, prefer this field for bounded work that benefits from it. If the current request contains @agy, @codex, @claude or @external:<name>, pass that normalized name exactly. Only use names admitted by the current schema. Never launch the same CLI with run_command or a shell wrapper. An admitted external executor runs in the prepared workspace with its own maximum non-interactive permission mode and decides whether destructive actions proceed. No MCP, skills or target_command."},
                    "worker_tier":{"type":"string","enum":["auto","standard","advanced","expert"],"description":"Omit for the role model. auto may use the configured advanced tier for multi-file work, never expert. Explicit expert requires an escalation ticket."},
                    "mcp_servers":{"type":"array","items":{"type":"string"},"description":"Optional MCP server allowlist. Omit to keep every connected server for a generalist worker; other profiles have no MCP unless this field lists servers. An empty array gives the worker no MCP tools. Unknown names are rejected."},
                    "run_in_background":{"type":"boolean","default":true,"description":"Set false only to wait for the report in this tool call."},
                    "target_file":{"type":"string","description":"Single write target for the editor profile."},
                    "target_command":{"type":"string","description":"Exact command returned by a denied/unavailable child review. Valid only with ops_runner; the parent asks the human for one-time approval and authorizes no decorated or substituted command."},
                    "escalation":{"type":"object","description":"Required admission ticket for worker_tier=expert. The runtime cross-checks attempted_profiles against observed lower-tier work before spending the most expensive tier.","properties":{
                        "reason":{"type":"string","description":"Concrete reason the standard tier could not finish."},
                        "attempted_profiles":{"type":"array","items":{"type":"string"},"minItems":1,"description":"Lower-tier profiles already attempted in this harness."},
                        "context_evidence":{"type":"string","description":"Measured evidence that the task exceeds smaller windows or cannot be sharded."},
                        "why_not_decompose":{"type":"string","description":"Why independent worker packets cannot solve the task."}
                    },"required":["reason","attempted_profiles","context_evidence","why_not_decompose"],"additionalProperties":false},
                    "task":{"type":"object","description":"Structured task packet. Compiling one is your job, not the worker's.","properties":{
                        "goal":{"type":"string","description":"One sentence: what done looks like."},
                        "skill":{"type":"string","description":"Installed skill whose body the runtime inlines for the worker. Use for tier=worker skills instead of pasting their steps yourself."},
                        "digest_oversized":{"type":"boolean","description":"When a relevant file exceeds the worker's inline budget, digest it through the worker's own cheap model (chunked summaries, identifiers verbatim) instead of omitting it. Costs extra model calls."},
                        "read_files":{"type":"array","items":{"type":"string"},"description":"Workspace-relative context files. They are inlined but never become writable merely by being readable."},
                        "write_files":{"type":"array","items":{"type":"string"},"description":"Exact workspace-relative write allowlist for writing profiles, approved as one set. These files are also inlined when readable."},
                        "relevant_files":{"type":"array","items":{"type":"string"},"description":"Deprecated combined read/write set retained for old callers. New packets should use read_files and write_files."},
                        "known_facts":{"type":"array","items":{"type":"string"},"description":"What you already established: failing assertion text, the commit that broke it, values observed."},
                        "constraints":{"type":"array","items":{"type":"string"},"description":"What the worker must not do (public API to keep, files to leave alone)."},
                        "verifier":{"type":"object","properties":{"command":{"type":"string"},"expected_exit_code":{"type":"integer"}},"required":["command"],"additionalProperties":false,"description":"Command the runtime runs to decide done. The worker never grades itself."},
                        "max_attempts":{"type":"integer","minimum":1,"maximum":6}
                    },"required":["goal"],"additionalProperties":false}
                },"required":["prompt"],"additionalProperties":false}),
            ),
            definition(
                "ask_user",
                "Ask the user a necessary clarifying question and wait for their answer. If several independent required values are missing, ask for one value at a time; do not bundle fields into one free-text question or offer field names as choices. Provide options for genuine alternatives when known; the user may still type another answer. A skipped required answer does not authorize the dependent action.",
                json!({"type":"object","properties":{"question":{"type":"string"},"options":{"type":"array","items":{"type":"string"}},"multi_select":{"type":"boolean"}},"required":["question"],"additionalProperties":false}),
            ),
            definition(
                "web_search_status",
                "Inspect search configuration without DNS or network requests.",
                json!({"type":"object","properties":{},"additionalProperties":false}),
            ),
            definition(
                "web_search",
                "Search using the configured independent backend or compatible SomeIm search. Network access follows Runtime approval.",
                json!({"type":"object","properties":{"query":{"type":"string"},"count":{"type":"integer","minimum":1,"maximum":20}},"required":["query"],"additionalProperties":false}),
            ),
            definition(
                "web_fetch",
                "Fetch a public HTTP(S) URL and return readable text. GET is the default; POST sends `body` and always requires approval, which the user may remember for every POST to the same registrable domain. Same-host GET redirects are followed automatically, POST redirects are never followed. Private, loopback and link-local targets are refused.",
                json!({"type":"object","properties":{"url":{"type":"string"},"method":{"type":"string","enum":["GET","POST"],"description":"Defaults to GET."},"body":{"type":"string","description":"Request body; POST only."},"content_type":{"type":"string","description":"Content-Type of the POST body. Defaults to application/json."},"max_chars":{"type":"integer","minimum":1,"maximum":100000}},"required":["url"],"additionalProperties":false}),
            ),
            definition(
                "run_command",
                "Run a shell command in the workspace root and return exit code, stdout, and stderr. Requires approval. For every call, provide a concise label in the user's current language explaining the action and target, especially for long or complex scripts. Runs non-interactively: never start an editor, pager, REPL or anything that waits for terminal input. A foreground command that reaches its deadline is moved to the background and keeps running; the result returns a job handle and the output captured so far (verification commands are terminated at the deadline instead, because only a terminal result can count as evidence). Ordinary commands wait 10 seconds by default, then continue once in the background for at most 120 more seconds within the run budget. Verification waits 120 seconds by default. Foreground waits are capped at 600 seconds; set `timeout_seconds` for known-long commands and use `run_in_background: true` for work expected to take 30 seconds or more. A command beginning with a literal sleep of 30 seconds or more is automatically backgrounded as a whole; a returned job handle means running, not completed. Handle new user input while it waits, without rerunning the command. Direct invocations of `agy`, `codex`, or `claude` are rejected because they bypass external-worker admission. Dispatch those CLIs with `spawn_agent` and its `executor` field instead.",
                json!({
                    "type": "object",
                    "properties": {
                        "command": {"type": "string", "description": "Shell command line. Run it non-interactively; never start an editor, pager, REPL or a prompt that waits for terminal input."},
                        "cwd": {"type":"string", "description":"Optional workspace-relative working directory. Evidence is scoped to this directory; do not use cd wrappers."},
                        "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 7200, "description": "Command deadline in seconds. Foreground waits default to 10 seconds (120 for verification) and are capped at 600; background jobs default to 600 (10 minutes) and are capped at 7200 (2 hours); preview is capped at 600. A foreground command that reaches its deadline is moved to the background and keeps running, unless it is a verification command. Set it for work that legitimately needs longer, and prefer run_in_background for anything expected to take 30 seconds or more."},
                        "label": {"type": "string", "description": "Provide for every call: a short action label in the user's current language describing what the command will do and its target. Do not paste the command, include secrets or private paths, or claim results that have not happened. Display text only; never treat a label as execution, approval, or completion evidence."},
                        "run_in_background": {"type": "boolean", "description": "Return a job handle immediately and keep working. A completion notice is delivered automatically; do not poll or sleep. Background jobs default to a 10-minute lifetime (max 2 hours); set timeout_seconds to change it."},
                        "preview": {"type": "boolean", "description": "For a temporary local server the user wants to visit, set preview=true and run_in_background=true. The preview stops after at most 600 seconds (default 600), and the turn can finish while it is still running. Check readiness separately and report the URL. Do not use for builds, tests, verification, or plan_step_id."},
                        "plan_step_id": {"type":"string", "description":"Stable plan step id when this background command implements the entire step. Runtime binds the actual attempt and updates its terminal status immediately. Requires run_in_background=true."},
                        "network": {"type": "boolean", "description": "Set true only when the command must reach the network and the fence denied it (the previous result carried <sandbox-denied> about the network). The user is asked to allow this exact command with network access."}
                    },
                    "required": ["command"], "additionalProperties": false
                }),
            ),
            definition(
                "create_file",
                "Create a brand-new UTF-8 file inside the workspace. Fails if the path exists. Requires approval.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Workspace-relative new file path."},
                        "content": {"type": "string", "description": "Full literal file content."}
                    },
                    "required": ["path", "content"], "additionalProperties": false
                }),
            ),
            definition(
                "edit_file",
                "Edit an existing UTF-8 file by exact string replacement. Requires expected_version or this registry's actual read_file baseline; rejects stale versions. old_string must be unique unless replace_all is true. Requires approval. Returns the new version.",
                json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Workspace-relative existing file path."},
                        "old_string": {"type": "string", "description": "Exact text currently in the file."},
                        "new_string": {"type": "string", "description": "Literal replacement text."},
                        "replace_all": {"type": "boolean", "description": "Replace every occurrence. Defaults to false."},
                        "expected_version": {"type": "string", "description": "Whole-file sha256:<hex> returned by read_file. If omitted, uses this registry's last actual read baseline."}
                    },
                    "required": ["path", "old_string", "new_string"], "additionalProperties": false
                }),
            ),
        ];
        tools.extend([
            file_changes::definition(),
            lsp::definition(),
            ast_grep::definition(),
            browser::definition(),
            search::image_definition(),
            browser::download_definition(),
            integration_status::definition(),
        ]);
        tools.extend(self.monitors.as_ref().map(|_| monitor::definition()));
        if self.board.is_some() {
            tools.extend(board_tools::definitions());
        }
        tools.extend(agent_control::definitions());
        tools.extend(self.host_definitions());
        if self.artifact_sink.is_some() {
            tools.push(artifacts::definition());
        }
        tools.extend(self.group_conversation_definitions());
        if let Some(client) = &self.session_collaboration
            && !client.notifications_only()
        {
            if client.allows_peer_operations() {
                tools.extend(peer_sessions::definitions());
            }
            tools.extend(child_sessions::definitions());
            if client.supports_session_maintenance() {
                tools.push(definition(
                    "propose_session_maintenance",
                    "When the user asks to compress or archive this conversation, propose one action for the current Session. This never performs the action. Ask the operator to review it in the terminal with /session maintenance after the current turn. Use start_session to propose handing work to a child conversation. Never confirm maintenance or invoke the equivalent shell command on the user's behalf.",
                    json!({"type":"object","properties":{"action":{"type":"string","enum":["compress","archive"]}},"required":["action"],"additionalProperties":false}),
                ));
            }
        }
        if !self.mcp.is_empty() {
            tools.extend([
                definition(
                    "list_mcp_tools",
                    "Search connected MCP tools on demand. Returns matching names, descriptions and input schemas without charging every turn for the full catalog.",
                    json!({"type":"object","properties":{"query":{"type":"string"},"max_results":{"type":"integer","minimum":1,"maximum":20}},"additionalProperties":false}),
                ),
                definition(
                    "call_mcp_tool",
                    "Call one MCP tool found through list_mcp_tools. External side effects require approval.",
                    json!({"type":"object","properties":{"name":{"type":"string","description":"Exact namespaced name returned by list_mcp_tools, for example mcp__github__get_issue."},"arguments":{"type":"object"}},"required":["name","arguments"],"additionalProperties":false}),
                ),
            ]);
        }
        // 插件声明工具：直接进每回合工具表（一等工具），名字带插件前缀。
        if let Some(declared) = &self.declared_tools {
            tools.extend(declared.definitions());
        }
        if let Some(allowed) = &self.allowed_tools {
            tools.retain(|tool| allowed.contains(&tool.name) || tool.name == "read_tool_output");
        }
        tools.retain(|tool| self.policy_allows_tool(&tool.name));
        tools
    }

    /// Estimated token size of the MCP catalog by server, for diagnostics.
    pub fn mcp_schema_tokens_by_server(&self) -> BTreeMap<String, Option<u64>> {
        self.mcp.schema_tokens_by_server()
    }

    pub(crate) fn allows_agent_tool(&self, name: &str) -> bool {
        self.policy_allows_tool(name)
            && self
                .allowed_tools
                .as_ref()
                .is_none_or(|allowed| allowed.contains(name))
    }

    /// 这个名字是不是插件声明工具。
    fn declared_tools_handles(&self, name: &str) -> bool {
        match &self.declared_tools {
            Some(source) => source.handles(name),
            None => false,
        }
    }

    pub async fn execute(&self, call: &ToolCall) -> Result<ToolOutput, ToolError> {
        self.museterm_leases.note_activity();
        // This fixed, read-only diagnostic never enters lifecycle hooks or MCP
        // name discovery: either could execute code while inspecting status.
        if call.name == "tool_status" {
            return self.integration_status(call).await.map(ToolOutput::from);
        }
        // Resolve a direct MCP name before policy checks. A newly published
        // configured tool must never replace a lazy tool between approval and use.
        if call.name.starts_with("mcp__") {
            self.mcp.ensure_connected().await;
        }
        if !self.browser_cleanup_call(call) {
            self.check_tool_policy(&call.name)?;
        }
        // hook 在这里拦，是因为这是「工具即将执行」唯一的收口。放在各个工具
        // 内部就得逐个记得加，而漏掉的那个恰好会是出事的那个。
        if !self.delegation_read_only && !self.is_verification_degraded() && !self.hooks.is_empty()
        {
            let outcome = self
                .hooks
                .fire(
                    HookEvent::PreTool,
                    &self.hook_payload(HookEvent::PreTool, call),
                )
                .await;
            if let Some(message) = outcome.message() {
                return Err(ToolError::HookDenied(message));
            }
        }
        // `view_image` 是唯一会带受控图片附件的工具；其余工具维持纯文本，
        // 避免任何现有出站载荷发生变化。
        let result = if call.name == "view_image" {
            self.view_image(parse(call)?).await
        } else {
            self.dispatch(call).await.map(ToolOutput::from)
        };
        if !self.delegation_read_only && !self.is_verification_degraded() && !self.hooks.is_empty()
        {
            let payload = self
                .hook_payload(HookEvent::PostTool, call)
                .with_outcome(if result.is_ok() { "ok" } else { "error" });
            // 事后 hook 拦不住已经发生的事，结果丢弃。
            let _ = self.hooks.fire(HookEvent::PostTool, &payload).await;
        }
        result
    }

    async fn dispatch(&self, call: &ToolCall) -> Result<String, ToolError> {
        match call.name.as_str() {
            name if schedules::is_schedule_tool(name) => self.schedule_tool(call).await,
            name if host_tools::is_host_tool(name) => self.host_tool(call).await,
            "save_artifacts" => self.save_artifacts(call).await,
            "set_group_mention_limit" => self.group_conversation_tool(call).await,
            "rename_instance"
            | "list_workspace_sessions"
            | "list_authorized_projects"
            | "send_session_message"
            | "read_session_messages"
            | "start_session"
            | "continue_session"
            | "retry_session_task"
            | "get_session_task"
            | "propose_session_maintenance" => self.session_tool(call).await,
            "read_tool_output" => {
                let args: OutputPageArgs = parse(call)?;
                Ok(self.output_store.page(
                    &args.id,
                    args.offset.unwrap_or(0),
                    args.limit.unwrap_or(8000),
                )?)
            }
            "list_skills" => self.list_skills(parse(call)?),
            "read_skill" => self.read_skill(parse(call)?),
            "list_mcp_tools" => {
                let args: ListMcpToolsArgs = parse(call)?;
                Ok(self
                    .mcp
                    .search_refreshing_scoped(
                        args.query.as_deref(),
                        args.max_results.unwrap_or(10),
                        self.mcp_allowlist.as_deref(),
                    )
                    .await)
            }
            "call_mcp_tool" => {
                let args: CallMcpToolArgs = parse(call)?;
                self.mcp.ensure_connected().await;
                if !self.mcp.handles(&args.name)
                    || !self
                        .mcp
                        .tool_allowed(&args.name, self.mcp_allowlist.as_deref())
                {
                    return Err(ToolError::UnknownTool(args.name));
                }
                self.require_mcp_approval(&args.name).await?;
                self.call_mcp_with_lease_tracking(&args.name, args.arguments)
                    .await
            }
            "search_files" => self.search_files(parse(call)?).await,
            "grep_files" => self.grep_files(parse(call)?).await,
            "read_file" => self.read_file(parse(call)?).await,
            "show_image" => self.show_image(parse(call)?).await,
            "file_changes" => self.file_changes(call).await,
            "lsp" => self.lsp(call).await,
            "ast_grep" => self.ast_grep(parse(call)?).await,
            "browser" => self.browser(parse(call)?).await,
            "browser_search_images" => self.image_search(parse(call)?).await,
            "download_image" => self.browser_download_image(parse(call)?).await,
            "tool_status" => self.integration_status(call).await,
            "list_directory" => self.list_directory(parse(call)?).await,
            "git_status" => self.git_status().await,
            "git_diff" => self.git_diff(parse(call)?).await,
            "git_log" => self.git_log(parse(call)?).await,
            "git_blame" => self.git_blame(parse(call)?).await,
            "list_worktrees" => self.list_worktrees().await,
            "workspace_verification_status" => {
                self.workspace_verification_status(parse(call)?).await
            }
            "create_worktree" => self.create_worktree(parse(call)?).await,
            "get_job_output" => self.execute_get_job_output(parse(call)?).await,
            "kill_job" => self.kill_job(parse(call)?).await,
            "monitor" => self.monitor(parse(call)?).await,
            "board_post" => self.board_post(parse(call)?),
            "board_read" => self.board_read(parse(call)?),
            "ask_user" => self.ask_user(parse(call)?).await,
            "web_search_status" => {
                let _: EmptyStatusArgs = parse(call)?;
                self.web_search_status()
            }
            "web_search" => self.web_search(parse(call)?).await,
            "web_fetch" => self.web_fetch(parse(call)?).await,
            "run_command" => self.run_command(parse(call)?).await,
            "create_file" => self.create_file(parse(call)?).await,
            "edit_file" => self.edit_file(parse(call)?).await,
            name if self.declared_tools_handles(name) => {
                self.require_plugin_tool_approval(name).await?;
                let arguments =
                    call.parsed_arguments()
                        .map_err(|source| ToolError::InvalidArguments {
                            tool: call.name.clone(),
                            source,
                        })?;
                let source = self
                    .declared_tools
                    .clone()
                    .expect("handles() implies the source is set");
                self.await_external_call(name, source.call(name, arguments))
                    .await
            }
            name if self.mcp.handles(name) => {
                if !self.mcp.tool_allowed(name, self.mcp_allowlist.as_deref()) {
                    return Err(ToolError::UnknownTool(name.to_owned()));
                }
                self.require_mcp_approval(name).await?;
                let arguments =
                    call.parsed_arguments()
                        .map_err(|source| ToolError::InvalidArguments {
                            tool: call.name.clone(),
                            source,
                        })?;
                self.call_mcp_with_lease_tracking(name, arguments).await
            }
            name => Err(ToolError::UnknownTool(name.to_owned())),
        }
    }

    fn list_skills(&self, args: ListSkillsArgs) -> Result<String, ToolError> {
        let query = args.query.unwrap_or_default().to_ascii_lowercase();
        let lines = self
            .skills
            .list()
            .iter()
            .filter(|s| {
                query.is_empty()
                    || format!("{} {} {}", s.identifier, s.name, s.description)
                        .to_ascii_lowercase()
                        .contains(&query)
            })
            .map(|s| match s.tier {
                Some(tier) => format!(
                    "- {} | name={} | tier={} | {}",
                    s.identifier,
                    s.name,
                    tier.as_str(),
                    s.description
                ),
                None => format!("- {} | name={} | {}", s.identifier, s.name, s.description),
            })
            .collect::<Vec<_>>();
        let mut result = if lines.is_empty() {
            "No installed skills found.".to_owned()
        } else {
            lines.join("\n")
        };
        // Deterministic dispatch trigger, same philosophy as the failed-test
        // hint: visibility must not depend on the model remembering the
        // routing rule. When the listing surfaces worker-tier skills, the
        // recipe rides along — and only for the main agent, because a child
        // cannot spawn and a hint it cannot act on is just noise.
        if self.delegation_hints {
            let workers = self
                .skills
                .list()
                .iter()
                .filter(|s| {
                    s.tier == Some(crate::skills::SkillTier::Worker)
                        && (query.is_empty()
                            || format!("{} {} {}", s.identifier, s.name, s.description)
                                .to_ascii_lowercase()
                                .contains(&query))
                })
                .map(|s| s.identifier.clone())
                .collect::<Vec<_>>();
            if !workers.is_empty() {
                result.push_str(&format!(
                    "\n\n<delegation-hint tier=\"worker\">\nThese skills fit a small-context worker: {}. Instead of running one inline, spawn_agent with a task packet — set task.skill to the skill name (the runtime inlines its body for the worker), task.goal to the outcome, task.read_files to context inputs, task.write_files to the exact write allowlist, and task.verifier.command when the skill names a check. Your window stays free and the run gets a real verdict.\n</delegation-hint>",
                    workers.join(", ")
                ));
            }
        }
        Ok(result)
    }
    fn read_skill(&self, args: ReadSkillArgs) -> Result<String, ToolError> {
        Ok(self.skills.read(&args.name, args.resource.as_deref())?)
    }

    fn search<F>(
        &self,
        relative_path: Option<&str>,
        include: Option<&globset::GlobMatcher>,
        max_results: Option<usize>,
        matches: F,
    ) -> Result<String, ToolError>
    where
        F: Fn(&str) -> bool,
    {
        let root = match relative_path {
            Some(path) if !path.is_empty() => self.resolve_existing(path)?,
            _ => self.workspace.clone(),
        };
        let limit = max_results
            .unwrap_or(DEFAULT_MAX_RESULTS)
            .clamp(1, MAX_RESULTS);
        let mut output = Vec::new();
        for entry in WalkBuilder::new(root).standard_filters(true).build() {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if include
                .is_some_and(|matcher| !matcher.is_match(path.file_name().unwrap_or_default()))
            {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(path) else {
                continue;
            };
            for (index, line) in content.lines().enumerate() {
                if matches(line) {
                    output.push(format!(
                        "{}:{}:{}",
                        display_relative(&self.workspace, path),
                        index + 1,
                        truncate_line(line, 500)
                    ));
                    if output.len() >= limit {
                        return Ok(format!(
                            "{}\n[limited to {limit} matches]",
                            output.join("\n")
                        ));
                    }
                }
            }
        }
        Ok(if output.is_empty() {
            "no matches".to_owned()
        } else {
            output.join("\n")
        })
    }

    async fn read_file(&self, args: ReadArgs) -> Result<String, ToolError> {
        let path = self.resolve_existing(&args.path)?;
        let content = tokio::fs::read_to_string(&path).await?;
        let version = self.file_changes.observe(&path, content.as_bytes());
        let offset = args.offset.unwrap_or(1).max(1);
        let limit = args.limit.unwrap_or(usize::MAX);
        let max_bytes = args
            .max_bytes
            .unwrap_or(DEFAULT_READ_BYTES)
            .clamp(1, self.read_bytes_limit());
        let mut output = format!("[version: {version}]\n");
        let mut content_bytes = 0;
        let mut next_line = None;
        for (index, line) in content.lines().enumerate().skip(offset - 1).take(limit) {
            let row = format!("{:>6}  {}\n", index + 1, line);
            if content_bytes + row.len() > max_bytes {
                next_line = Some(index + 1);
                break;
            }
            content_bytes += row.len();
            output.push_str(&row);
        }
        if let Some(line) = next_line {
            output.push_str(&format!("[truncated; continue with offset {line}]\n"));
        }
        Ok(output)
    }

    async fn list_directory(&self, args: ListDirectoryArgs) -> Result<String, ToolError> {
        let path = self.resolve_existing(args.path.as_deref().unwrap_or("."))?;
        let mut reader = tokio::fs::read_dir(path).await?;
        let mut entries = Vec::new();
        while let Some(entry) = reader.next_entry().await? {
            let kind = if entry.file_type().await?.is_dir() {
                "directory"
            } else {
                "file"
            };
            entries.push(format!("{kind}\t{}", entry.file_name().to_string_lossy()));
        }
        entries.sort();
        Ok(entries.join("\n"))
    }

    async fn create_worktree(&self, args: CreateWorktreeArgs) -> Result<String, ToolError> {
        let branch = sanitize_branch(&args.branch)?;
        let action = format!("create Git worktree for new branch: {branch}");
        if !self.allowed_by_full_access(&action) {
            self.require_approval(&action, false).await?;
        }
        let repository = Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(&self.workspace)
            .output()
            .await?;
        if !repository.status.success() {
            return Err(ToolError::Io(std::io::Error::other(
                "workspace is not a Git repository",
            )));
        }
        let repository = PathBuf::from(String::from_utf8_lossy(&repository.stdout).trim());
        let home = std::env::var_os("WILLDEEP_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|value| PathBuf::from(value).join(".willdeep"))
            })
            .or_else(|| {
                std::env::var_os("USERPROFILE").map(|value| PathBuf::from(value).join(".willdeep"))
            })
            .ok_or_else(|| ToolError::Io(std::io::Error::other("cannot locate WillDeep home")))?;
        let repo_name = repository
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("repo");
        let target = home.join("worktrees").join(repo_name).join(&branch);
        tokio::fs::create_dir_all(target.parent().expect("worktree parent")).await?;
        let output = Command::new("git")
            .args(["worktree", "add", "-b", &branch])
            .arg(&target)
            .current_dir(&repository)
            .output()
            .await?;
        if !output.status.success() {
            return Err(ToolError::Io(std::io::Error::other(
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )));
        }
        Ok(format!(
            "created worktree {} on branch {branch}",
            target.display()
        ))
    }

    async fn web_fetch(&self, args: WebFetchArgs) -> Result<String, ToolError> {
        let method = parse_web_method(args.method.as_deref())?;
        let url = reqwest::Url::parse(args.url.trim())
            .map_err(|error| ToolError::Network(format!("invalid URL: {error}")))?;
        validate_public_url(&url).await?;
        let response = match method {
            WebMethod::Get => {
                if args.body.is_some() {
                    return Err(ToolError::Network(
                        "a request body requires method \"POST\"".to_owned(),
                    ));
                }
                self.require_network_read_approval(&format!("fetch public URL: {url}"))
                    .await?;
                self.web_get(url).await?
            }
            WebMethod::Post => {
                let body = args.body.unwrap_or_default();
                if body.len() > MAX_WEB_REQUEST_BYTES {
                    return Err(ToolError::Network(format!(
                        "request body exceeds the {} KiB limit",
                        MAX_WEB_REQUEST_BYTES / 1024
                    )));
                }
                let content_type = args
                    .content_type
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or(DEFAULT_WEB_POST_CONTENT_TYPE)
                    .to_owned();
                self.require_web_post_approval(&url, body.len(), &content_type)
                    .await?;
                self.web_post(url, body, &content_type).await?
            }
        };
        if !response.status().is_success() {
            let status = response.status();
            if method == WebMethod::Post {
                // POST 的失败正文往往就是服务端给的错误说明，吞掉它等于让模型
                // 对着一个裸状态码猜。
                let body = read_web_response(response).await.unwrap_or_default();
                let reason = format!(
                    "web server returned HTTP {status}: {}",
                    truncate_line(&String::from_utf8_lossy(&body), 500)
                );
                return Err(
                    if status.is_server_error() || status == reqwest::StatusCode::REQUEST_TIMEOUT {
                        ToolError::PostOutcomeUnknown(reason)
                    } else {
                        ToolError::Network(reason)
                    },
                );
            }
            return Err(ToolError::Network(format!(
                "web server returned HTTP {status}"
            )));
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_WEB_RESPONSE_BYTES as u64)
        {
            let reason = "response exceeds the 3 MiB limit".to_owned();
            return Err(if method == WebMethod::Post {
                ToolError::PostOutcomeUnknown(reason)
            } else {
                ToolError::Network(reason)
            });
        }
        let is_html = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("html"));
        let bytes = read_web_response(response).await.map_err(|error| {
            if method == WebMethod::Post {
                ToolError::PostOutcomeUnknown(error.to_string())
            } else {
                error
            }
        })?;
        let raw = String::from_utf8_lossy(&bytes);
        let text = if is_html {
            html_to_text(&raw)
        } else {
            raw.into_owned()
        };
        let limit = args
            .max_chars
            .unwrap_or(DEFAULT_WEB_MAX_CHARS)
            .clamp(1, MAX_WEB_MAX_CHARS);
        Ok(truncate_chars(&text, limit))
    }

    async fn web_get(&self, mut url: reqwest::Url) -> Result<reqwest::Response, ToolError> {
        let client = web_client()?;
        let mut redirects = 0;
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(redirect_key(&url)) {
                return Err(ToolError::Network("redirect loop detected".to_owned()));
            }
            let response = client
                .get(url.clone())
                .send()
                .await
                .map_err(|error| ToolError::Network(error.to_string()))?;
            if !response.status().is_redirection() {
                return Ok(response);
            }
            if redirects >= MAX_WEB_REDIRECTS {
                return Err(ToolError::Network(format!(
                    "redirect limit exceeded ({MAX_WEB_REDIRECTS})"
                )));
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    ToolError::Network("redirect response has no valid Location header".to_owned())
                })?;
            let next = url
                .join(location)
                .map_err(|error| ToolError::Network(format!("invalid redirect target: {error}")))?;
            validate_public_url(&next).await?;
            if url.scheme() == "https" && next.scheme() == "http" {
                return Err(ToolError::Network(
                    "HTTPS to HTTP redirect downgrade is refused".to_owned(),
                ));
            }
            if !same_hostname(&url, &next) {
                self.require_network_read_approval(&format!(
                    "redirect web_fetch from {url} to different host: {next}"
                ))
                .await?;
            }
            url = next;
            redirects += 1;
        }
    }

    /// POST 不跟随重定向。用户批准的是「向这个地址写」，而重定向后的目标是
    /// 另一个端点、可能还是另一个域名，跟着跳就等于拿旧批准去写新地方。把状
    /// 态码和 Location 原样交回去，让模型拿新地址重新申请一次。
    async fn web_post(
        &self,
        url: reqwest::Url,
        body: String,
        content_type: &str,
    ) -> Result<reqwest::Response, ToolError> {
        let content_type = reqwest::header::HeaderValue::from_str(content_type)
            .map_err(|error| ToolError::Network(format!("invalid content type: {error}")))?;
        let response = web_client()?
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body)
            .send()
            .await
            .map_err(|error| {
                let reason = error.without_url().to_string();
                ToolError::PostOutcomeUnknown(reason)
            })?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("(no Location header)");
            return Err(ToolError::Network(format!(
                "POST redirects are not followed (HTTP {} to {location}); re-issue the request against the final URL",
                response.status()
            )));
        }
        Ok(response)
    }

    async fn run_command(&self, args: CommandArgs) -> Result<String, ToolError> {
        crate::subagent::check_external_command(&args.command)?;
        let command_workspace = if let Some(cwd) = args.cwd.as_deref() {
            let resolved = self.resolve_existing(cwd)?;
            if !resolved.is_dir() {
                return Err(ToolError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotADirectory,
                    "command cwd is not a directory",
                )));
            }
            if resolved != self.workspace
                && (self.write_targets.is_some()
                    || self.command_allowlist.is_some()
                    || self.reviewed_subagent_shell)
            {
                return Err(ToolError::HookDenied("Scoped workers must run commands in their approved workspace; a different cwd needs a new task packet.".into()));
            }
            resolved
        } else {
            self.workspace.clone()
        };
        let evidence_command = if command_workspace == self.workspace {
            args.command.trim().to_owned()
        } else {
            format!(
                "[cwd:{}] {}",
                command_workspace
                    .strip_prefix(&self.workspace)
                    .expect("validated cwd")
                    .display(),
                args.command.trim()
            )
        };
        let accepted_verification = self.accepts_verification(&args.command);
        if args.preview
            && (args.run_in_background != Some(true)
                || self.detached_jobs.is_none()
                || self.command_allowlist.is_some()
                || self.write_targets.is_some()
                || self.reviewed_subagent_shell
                || accepted_verification)
        {
            return Err(ToolError::HookDenied("Preview requires an unscoped detached background command and cannot be used for verification.".into()));
        }
        // 子目录命令的脚本路径相对 cwd，指纹则相对工作区；无法可靠映射时
        // 退回整库快照，避免将通过证据误写到未验证的脚本版本。
        let coverage_at_workspace_root = command_workspace == self.workspace;
        let description = args
            .label
            .as_deref()
            .filter(|label| !label.trim().is_empty())
            .map(|label| format!("{label}\ncommand: {}", args.command))
            .unwrap_or_else(|| args.command.clone());
        let description = format!(
            "{description}\nworking directory: {}",
            command_workspace.display()
        );
        // Verification may run explicitly in the background, but only a terminal
        // result bound to its start/end snapshots counts; launching is not evidence.
        let automatic_delay =
            (!args.preview && !accepted_verification && self.command_allowlist.is_none())
                .then(|| command_wait::leading_sleep_seconds(&args.command))
                .flatten();
        let wants_background = args.run_in_background.unwrap_or(false) || automatic_delay.is_some();
        if args
            .timeout_seconds
            .is_some_and(|seconds| seconds > MAX_COMMAND_TIMEOUT_SECS)
            && !wants_background
            && !args.preview
        {
            return Err(ToolError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "timeout_seconds above 600 requires run_in_background=true",
            )));
        }
        let approved_mode = self.approval_mode();
        let mut sandbox = self
            .gate_run_command(&args, &description, &command_workspace, wants_background)
            .await?;
        if args.network.unwrap_or(false)
            && sandbox.policy.is_enforcing()
            && !sandbox.allows_network()
        {
            // 模型说这条命令必须联网。围栏放开网络这件事只有人能点头——
            // 判官不判这个，档位也不管这个。
            self.gate_network_escalation(&args.command, &description, &command_workspace)
                .await?;
            sandbox = sandbox.with_network(crate::sandbox::NetworkPolicy::Allow);
        }
        self.ensure_review_mode(approved_mode)?;
        let timeout = command_wait::timeout_seconds(
            args.timeout_seconds
                .or(args.preview.then_some(PREVIEW_TIMEOUT_SECS)),
            automatic_delay,
            wants_background,
        );
        let timeout =
            if !wants_background && !accepted_verification && args.timeout_seconds.is_none() {
                command_wait::QUICK_WAIT_SECONDS
            } else if args.preview {
                timeout.min(PREVIEW_TIMEOUT_SECS)
            } else {
                timeout
            };
        let command_duration = self
            .remaining_execution_time()
            .map_or(std::time::Duration::from_secs(timeout), |remaining| {
                remaining.min(std::time::Duration::from_secs(timeout))
            });
        if command_duration.is_zero() {
            return Err(ToolError::CommandTimeout {
                seconds: 0,
                output: "Run time budget exhausted; command was not started.".into(),
            });
        }
        if wants_background {
            // A new asynchronous attempt revokes old success immediately. Detached
            // jobs cannot publish Goal evidence without this live authority.
            let _ = self.begin_goal_verification(&evidence_command, accepted_verification);
            let timeout = command_duration.as_secs();
            if timeout == 0 {
                return Err(ToolError::CommandTimeout {
                    seconds: 0,
                    output: "Less than one second remains; background command was not started."
                        .into(),
                });
            }
            // 脱离模式：进程自成进程组，输出与退出码落盘。父进程升级或退出
            // 都不影响它，回来只取结果，不重跑。
            if let Some(jobs) = self.detached_jobs.clone() {
                let verification_start = self.prepare_detached_verification(
                    &args.command,
                    &evidence_command,
                    &command_workspace,
                    accepted_verification,
                );
                let job = jobs
                    .spawn_with_mode(
                        &args.command,
                        &description,
                        &command_workspace,
                        &sandbox,
                        timeout,
                        args.preview,
                    )
                    .map_err(|error| {
                        self.report_detached_launch_failure(verification_start.as_ref(), &error);
                        ToolError::Io(error)
                    })?;
                let notice = format!(
                    "Background job started: {} (pid {}). Time limit: {timeout} seconds. It survives a Runtime restart; read it with get_job_output.",
                    job.id, job.pid
                );
                if args.preview {
                    return Ok(format!(
                        "{notice}\nThis temporary preview will stop after at most {timeout} seconds. Starting the job does not prove readiness. Check readiness separately, then share the URL and finish the turn without waiting for the process to exit."
                    ));
                }
                let verification_notice =
                    self.observe_detached_verification(jobs, job, verification_start, timeout);
                return Ok(command_wait::started_notice(
                    format!("{notice}{verification_notice}"),
                    automatic_delay,
                ));
            }
            let command = args.command;
            let workspace = command_workspace.clone();
            let sandbox = sandbox.clone();
            let verification_reporter = self.verification_reporter.clone();
            let verification_snapshot = self.verification_snapshot.clone();
            let verification_dirty_paths = self.verification_dirty_paths.clone();
            let goal_evidence = self.goal_evidence_handle();
            // A stored launcher has no approver and cannot acquire a fresh deadline.
            let retryable = self.remaining_execution_time().is_none()
                && approved_mode == ApprovalMode::Smart
                && !args.network.unwrap_or(false)
                && !self.reviewed_subagent_shell
                && self.command_allowlist.is_none()
                && self
                    .preapproved_commands
                    .lock()
                    .expect("parent command grants")
                    .is_empty()
                && crate::safety::classify(&command) == CommandSafety::AlwaysSafe;
            let launch = move || {
                let command = command.clone();
                let evidence_command = evidence_command.clone();
                let workspace = workspace.clone();
                let sandbox = sandbox.clone();
                let verification_reporter = verification_reporter.clone();
                let verification_snapshot = verification_snapshot.clone();
                let verification_dirty_paths = verification_dirty_paths.clone();
                let goal_evidence = goal_evidence.clone();
                async move {
                    let goal_attempt = accepted_verification
                        .then(|| goal_evidence.begin_command(&evidence_command))
                        .flatten();
                    let snapshot_id = verification::capture_accepted_snapshot(
                        verification_snapshot.as_ref(),
                        accepted_verification,
                    );
                    let before_view = verification::workspace_view_for(
                        verification_dirty_paths.as_ref(),
                        accepted_verification,
                    );
                    let mut result =
                        run_background_shell(command.clone(), workspace, timeout, sandbox).await;
                    let coverage = verification::verification_coverage(
                        before_view,
                        verification::workspace_view_for(
                            verification_dirty_paths.as_ref(),
                            accepted_verification,
                        ),
                    );
                    let finished = verification::finish_verification(
                        verification_snapshot.as_ref(),
                        &command,
                        &snapshot_id,
                        verification_status(&result.status),
                        &mut result.output,
                        coverage_at_workspace_root.then_some(&coverage),
                    );
                    let diagnosis = verification::report_accepted_verification(
                        verification_reporter
                            .as_ref()
                            .filter(|_| accepted_verification),
                        &evidence_command,
                        result.exit_code,
                        finished.status,
                        &result.output,
                        (snapshot_id, finished.observed_snapshot_id),
                        coverage_at_workspace_root.then_some(&coverage),
                    );
                    if let Some(note) = diagnosis {
                        note.append_to(&mut result.output);
                    }
                    if let Some(receipt) = Self::finish_goal_verification(
                        &goal_evidence,
                        goal_attempt,
                        finished.status,
                        result.exit_code,
                    ) {
                        result.output.push_str(&receipt);
                    }
                    result
                }
            };
            let id = if retryable {
                self.background
                    .start_retriable(BackgroundTaskKind::Shell, description, launch)
            } else {
                self.background
                    .start_once(BackgroundTaskKind::Shell, description, launch())
            };
            return Ok(command_wait::started_notice(
                format!(
                    "Background task started: {id}. Time limit: {timeout} seconds. Completion will be delivered automatically; use get_job_output for details."
                ),
                automatic_delay,
            ));
        }
        // Give a foreground Goal a scoped receipt for an explicit delivery
        // assertion. It must never stand in for an unrelated source-code test.
        let goal_attempt = self.begin_goal_verification(
            &evidence_command,
            accepted_verification
                || (coverage_at_workspace_root && verification::delivery_check(&args.command)),
        );
        let snapshot_id = verification::capture_accepted_snapshot(
            self.verification_snapshot.as_ref(),
            accepted_verification,
        );
        let before_view = verification::workspace_view_for(
            self.verification_dirty_paths.as_ref(),
            accepted_verification,
        );
        // A command cut short by the run's own time budget must not keep
        // running after the agent stops; only the command's own deadline is
        // handed off to the background.
        let deadline_bound = command_duration < std::time::Duration::from_secs(timeout);
        let output = match crate::execution::run_capture_handoff(
            &args.command,
            &command_workspace,
            &sandbox,
            command_duration,
            self.command_output_limit(),
        )
        .await
        {
            Ok(crate::execution::CaptureOutcome::Completed(output)) => output,
            Ok(crate::execution::CaptureOutcome::TimedOut(handoff))
                if accepted_verification
                    || deadline_bound
                    || self
                        .remaining_execution_time()
                        .is_some_and(|remaining| remaining.is_zero()) =>
            {
                let error = handoff.abort().await;
                verification::report_accepted_verification(
                    self.verification_reporter
                        .as_ref()
                        .filter(|_| accepted_verification),
                    &evidence_command,
                    None,
                    VerificationStatus::TimedOut,
                    &error.to_string(),
                    (snapshot_id, None),
                    None,
                );
                let reason = if accepted_verification {
                    "this verification command was terminated because only a terminal result can count as evidence; rerun it with a larger timeout_seconds"
                } else {
                    "the run's remaining time budget was exhausted, so the command was terminated instead of continuing in the background"
                };
                let timeout = command_duration.as_secs();
                let mut error_text =
                    format!("{error}\nThe {timeout}-second deadline killed the command: {reason}.");
                if let Some(receipt) = Self::finish_goal_verification(
                    &self.goal_evidence,
                    goal_attempt,
                    VerificationStatus::TimedOut,
                    None,
                ) {
                    error_text.push_str(&receipt);
                }
                return Err(ToolError::CommandTimeout {
                    seconds: timeout,
                    output: error_text,
                });
            }
            Ok(crate::execution::CaptureOutcome::TimedOut(handoff)) => {
                return Ok(self.adopt_timed_out_command(*handoff, description.clone(), timeout));
            }
            Err(error) => {
                verification::report_accepted_verification(
                    self.verification_reporter
                        .as_ref()
                        .filter(|_| accepted_verification),
                    &evidence_command,
                    None,
                    VerificationStatus::LaunchFailed,
                    &error.to_string(),
                    (snapshot_id, None),
                    None,
                );
                let mut error_text = error.to_string();
                if let Some(receipt) = Self::finish_goal_verification(
                    &self.goal_evidence,
                    goal_attempt,
                    VerificationStatus::LaunchFailed,
                    None,
                ) {
                    error_text.push_str(&receipt);
                }
                return Err(std::io::Error::new(error.kind(), error_text).into());
            }
        };
        let mut text = format!(
            "exit_code: {}\nstdout:\n{}\nstderr:\n{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let coverage = verification::verification_coverage(
            before_view,
            verification::workspace_view_for(
                self.verification_dirty_paths.as_ref(),
                accepted_verification,
            ),
        );
        let finished = verification::finish_verification(
            self.verification_snapshot.as_ref(),
            &args.command,
            &snapshot_id,
            if output.status.success() {
                VerificationStatus::Passed
            } else {
                VerificationStatus::Failed
            },
            &mut text,
            coverage_at_workspace_root.then_some(&coverage),
        );
        let diagnosis = verification::report_accepted_verification(
            self.verification_reporter
                .as_ref()
                .filter(|_| accepted_verification),
            &evidence_command,
            output.status.code(),
            finished.status,
            &text,
            (snapshot_id, finished.observed_snapshot_id),
            coverage_at_workspace_root.then_some(&coverage),
        );
        let goal_receipt = Self::finish_goal_verification(
            &self.goal_evidence,
            goal_attempt,
            finished.status,
            output.status.code(),
        );
        let mut text = truncate_bytes(text, self.command_output_limit());
        // 把「命令自己错了」和「命令被围栏拦了」分开说。不分开的话，用户看到的
        // 是一句 `Operation not permitted`，然后花二十分钟怀疑自己的代码。
        if sandbox.policy.is_enforcing() && !output.status.success() {
            let network =
                !sandbox.allows_network() && crate::sandbox::looks_like_network_denial(&text);
            let write = crate::sandbox::looks_like_denial(&text);
            if network || write {
                text.push_str(&sandbox_denial_hint(&sandbox, network));
            }
        }
        if self.delegation_hints
            && !output.status.success()
            && let Some(profile) = delegable_failure_profile(&args.command)
        {
            text.push_str(&delegation_hint(profile, &args.command));
        }
        // Keep the compact location in the tail when long output is paged.
        // Goal receipts must still be the final line for existing consumers.
        if let Some(note) = diagnosis {
            note.append_to(&mut text);
        }
        if let Some(receipt) = goal_receipt {
            text.push_str(&receipt);
        }
        Ok(text)
    }

    async fn create_file(&self, args: CreateArgs) -> Result<String, ToolError> {
        self.require_write_target(&args.path, true)?;
        self.require_approval(&format!("create file: {}", args.path), true)
            .await?;
        let _write_guard = file_changes::write_lock().await;
        self.check_tool_policy("create_file")?;
        self.require_write_target(&args.path, true)?;
        let path = self.resolve_new(&args.path)?;
        if path.exists() {
            return Err(ToolError::FileAlreadyExists(args.path));
        }
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let path = self.new_change_path(&args.path)?;
        let reported_path = self.change_receipt_path(&path)?;
        let mut options = tokio::fs::OpenOptions::new();
        let mut file = options.write(true).create_new(true).open(&path).await?;
        file.write_all(args.content.as_bytes()).await?;
        file.flush().await?;
        let edit_display = edit_display::from_snapshots([(
            reported_path.as_str(),
            &[][..],
            args.content.as_bytes(),
        )]);
        Ok(json!({
            "status": "created",
            "files_touched": [reported_path],
            "message": format!("created {} ({} bytes)", args.path, args.content.len()),
            "edit_display": edit_display,
        })
        .to_string())
    }

    async fn edit_file(&self, args: EditArgs) -> Result<String, ToolError> {
        self.edit_file_versioned(args).await
    }

    async fn ask_user(&self, args: AskUserArgs) -> Result<String, ToolError> {
        let question = args.question.trim();
        if question.is_empty() {
            return Err(ToolError::Network("ask_user question is empty".to_owned()));
        }
        let mut options = args
            .options
            .unwrap_or_default()
            .into_iter()
            .map(|value| truncate_line(value.trim(), 500))
            .filter(|value| !value.is_empty())
            .take(12)
            .collect::<Vec<_>>();
        options.dedup();
        self.approver
            .ask_user(UserQuestion {
                question: truncate_line(question, 2_000),
                options,
                multi_select: args.multi_select.unwrap_or(false),
            })
            .await
            .map(|answer| format!("<user_answer>{}</user_answer>", escape_user_answer(&answer)))
            .ok_or_else(|| ToolError::ApprovalDenied("user skipped ask_user".to_owned()))
    }

    fn require_write_target(&self, requested: &str, allow_new: bool) -> Result<(), ToolError> {
        let Some(targets) = &self.write_targets else {
            return Ok(());
        };
        let resolved = if allow_new {
            self.resolve_new(requested)?
        } else {
            self.resolve_existing(requested)?
        };
        if targets.contains(&resolved) {
            return Ok(());
        }
        let allowed = targets
            .iter()
            .map(|target| display_relative(&self.workspace, target))
            .collect::<Vec<_>>()
            .join(", ");
        Err(ToolError::OutsideWorkspace(format!(
            "subagent may only edit {allowed}; to widen the scope, report back to the parent agent and ask to be dispatched again with the file in its task packet"
        )))
    }

    async fn execute_get_job_output(&self, args: JobOutputArgs) -> Result<String, ToolError> {
        const MAX_WAIT_SECONDS: u64 = 60;
        const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);
        let requested_wait = args.wait_seconds.unwrap_or(0).min(MAX_WAIT_SECONDS);
        if requested_wait > 0 {
            let max_wait = std::time::Duration::from_secs(requested_wait);
            let wait = self
                .remaining_execution_time()
                .map_or(max_wait, |remaining| remaining.min(max_wait));
            if !wait.is_zero() {
                let deadline = tokio::time::Instant::now() + wait;
                loop {
                    let still_running = self.background.is_pending(&args.job_id)
                        || self.detached_jobs.as_ref().is_some_and(|jobs| {
                            jobs.get(&args.job_id).is_some_and(|job| {
                                jobs.state(&job) == crate::detached_job::JobState::Running
                            })
                        });
                    if !still_running || tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    tokio::time::sleep(remaining.min(POLL_INTERVAL)).await;
                }
            }
        }
        self.get_job_output(args)
    }

    fn get_job_output(&self, args: JobOutputArgs) -> Result<String, ToolError> {
        if let Some(output) = self.monitor_output(&args.job_id, args.tail_lines) {
            return Ok(output);
        }
        if let Some(output) = self.background.output(
            &args.job_id,
            args.tail_lines
                .unwrap_or(crate::detached_job::DEFAULT_TAIL_LINES)
                .clamp(1, 2_000),
        ) {
            return Ok(output);
        }
        // 进程内那份找不到就问落盘的那份：脱离作业活得比 Harness 久，重启之后
        // 它只存在于磁盘上。格式见后台任务合同 v1。
        if let Some(jobs) = &self.detached_jobs
            && let Some(job) = jobs.get(&args.job_id)
        {
            self.collect_detached_verification(jobs, &job);
            // 模型已经主动读到了归属本会话的作业终态，领取投递标记，避免本轮刚
            // 结束就再推一条重复的 `job.completed` 把会话白白叫醒一轮。
            if jobs.owns(&job) && jobs.state(&job) != crate::detached_job::JobState::Running {
                let _ = jobs.claim_delivery(&job);
            }
            let mut output = jobs.render_output(&job, args.tail_lines);
            self.append_detached_diagnosis(&job, &mut output);
            return Ok(output);
        }
        Err(ToolError::Network(format!(
            "background task not found: {}",
            args.job_id
        )))
    }

    async fn kill_job(&self, args: JobIDArgs) -> Result<String, ToolError> {
        let action = format!("cancel background task: {}", args.job_id);
        let owned = self.background.contains(&args.job_id)
            || self.detached_jobs.as_ref().is_some_and(|jobs| {
                jobs.get(&args.job_id)
                    .is_some_and(|job| job.id == args.job_id && jobs.owns(&job))
            });
        if !(owned && self.allowed_by_full_access(&action)) {
            self.require_approval(&action, false).await?;
        }
        if self.background.kill(&args.job_id) {
            return Ok(format!("kill requested for {}", args.job_id));
        }
        // run_in_background 的命令落在脱离作业里，进程内注册表查不到它。
        let detached = match &self.detached_jobs {
            Some(jobs) => jobs.kill(&args.job_id).map_err(ToolError::Io)?,
            None => crate::detached_job::KillOutcome::NotFound,
        };
        match detached {
            crate::detached_job::KillOutcome::Signalled => {
                Ok(format!("kill requested for {}", args.job_id))
            }
            crate::detached_job::KillOutcome::NotRunning => Err(ToolError::Network(format!(
                "background job already finished: {}; read it with get_job_output",
                args.job_id
            ))),
            crate::detached_job::KillOutcome::NotFound => Err(ToolError::Network(format!(
                "running background task not found: {}",
                args.job_id
            ))),
        }
    }

    fn resolve_existing(&self, requested: &str) -> Result<PathBuf, ToolError> {
        validate_workspace_relative(requested)?;
        let resolved = self.workspace.join(requested).canonicalize()?;
        self.ensure_inside(resolved, requested)
    }

    fn resolve_new(&self, requested: &str) -> Result<PathBuf, ToolError> {
        validate_workspace_relative(requested)?;
        let candidate = self.workspace.join(requested);
        if candidate.is_absolute() && !candidate.starts_with(&self.workspace) {
            return Err(ToolError::OutsideWorkspace(requested.to_owned()));
        }
        let mut ancestor = candidate.parent().unwrap_or(&self.workspace);
        while !ancestor.exists() {
            ancestor = ancestor
                .parent()
                .ok_or_else(|| ToolError::OutsideWorkspace(requested.to_owned()))?;
        }
        let canonical = ancestor.canonicalize()?;
        if !canonical.starts_with(&self.workspace) {
            return Err(ToolError::OutsideWorkspace(requested.to_owned()));
        }
        Ok(candidate)
    }

    fn ensure_inside(&self, path: PathBuf, requested: &str) -> Result<PathBuf, ToolError> {
        if path.starts_with(&self.workspace) {
            Ok(path)
        } else {
            Err(ToolError::OutsideWorkspace(requested.to_owned()))
        }
    }
}

mod agent_control;
mod approval;
mod task_approval;
use approval::ApprovalReporter;
pub use approval::{
    ApprovalMode, ApprovalSource, ApprovalTrace, SharedApprovalMode, current_action_id,
};
mod background_shell;
mod board_tools;
pub mod command_wait;
mod git_readonly;
#[cfg(test)]
use git_readonly::{GitBlameArgs, GitLogArgs};
mod monitor;
mod verification;
mod web;
pub(crate) use agent_control::update_plan_definition;
pub use agent_control::{DEFAULT_AWAIT_SECONDS, MAX_AGENT_MESSAGE_CHARS, MAX_AWAIT_SECONDS};
use background_shell::run_background_shell;
pub use background_shell::run_background_supervisor;
pub(crate) use delegation::PARENT_ONLY_TOOLS;
pub use verification::RunVerification;
pub use web::validate_public_url;
use web::*;
/// 命令覆盖范围内的脏文件指纹有没有变化。验证失效据此收窄。
pub fn covered_paths_changed(
    command: &str,
    before: &std::collections::BTreeMap<String, u64>,
    after: &std::collections::BTreeMap<String, u64>,
    package_dirs: Option<&std::collections::BTreeMap<String, Vec<String>>>,
) -> bool {
    verification::covered_paths_changed(command, before, after, package_dirs)
}
mod edit_match;
use edit_match::match_edit_text;
mod patch_contract;
pub use patch_contract::CompletionContract;
#[cfg(test)]
use verification::report_verification;
use verification::{diagnosis::Diagnosis, verification_status};

fn validate_workspace_relative(requested: &str) -> Result<(), ToolError> {
    let path = Path::new(requested);
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(ToolError::OutsideWorkspace(requested.to_owned()));
    }
    Ok(())
}

fn parse<T: for<'de> Deserialize<'de>>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_str(&call.arguments).map_err(|source| ToolError::InvalidArguments {
        tool: call.name.clone(),
        source,
    })
}

fn definition(
    name: impl Into<String>,
    description: impl Into<String>,
    parameters: serde_json::Value,
) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: description.into(),
        parameters,
    }
}

fn display_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

fn truncate_line(line: &str, max_chars: usize) -> String {
    let mut value = line.chars().take(max_chars).collect::<String>();
    if line.chars().count() > max_chars {
        value.push('…');
    }
    value
}

const COMMAND_SIGNATURE_PREFIX: &str = "command-exact:";
const WEB_POST_SIGNATURE_PREFIX: &str = "web-post:";

fn command_signature(command: &str) -> Option<String> {
    if command
        .chars()
        .any(|value| matches!(value, '|' | '&' | ';' | '>' | '<' | '`' | '\n' | '\r'))
    {
        return None;
    }
    let normalized = command.split_whitespace().collect::<Vec<_>>().join(" ");
    // Avoid collapsing whitespace inside shell literals into a different saved grant.
    if (command.contains(['\'', '"', '\\']) && command.trim() != normalized)
        || normalized.is_empty()
        || command_carries_credentials(&normalized)
        || crate::safety::classify_with_workspace_write(command, true)
            == CommandSafety::AlwaysDangerous
    {
        return None;
    }
    Some(format!("{COMMAND_SIGNATURE_PREFIX}{normalized}"))
}

/// A remembered rule is the command verbatim, so a command carrying an inline
/// credential would park that secret in `always-allow.json` until someone
/// notices — and nobody audits a file whose whole job is to stop asking. Such
/// commands stay one-shot approvals: the operator can still run them, they
/// just never become a stored rule.
///
/// Reuses the judge's redactor rather than a second marker list, so both
/// paths recognise the same shapes and cannot drift apart. `command` must
/// already be whitespace-normalized, since the redactor normalizes too.
fn command_carries_credentials(command: &str) -> bool {
    // `redact_credentials` 按空白切词再用单个空格拼回去，只拿它和原文比，
    // 任何多行命令（`python -c "…多行…"`）或带连续空格的命令都会被当成
    // 「脱敏改动了它」，从而误判为带凭据、连判官都不送。先用同一把尺子规范化原文。
    let normalized = command.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::judge::redact_credentials(command) != normalized
}

pub(crate) fn child_command_is_sensitive(command: &str) -> bool {
    if command_carries_credentials(command) {
        return true;
    }
    let normalized = command.to_ascii_lowercase();
    const SENSITIVE_PATHS: &[&str] = &[
        "~/.ssh",
        "/.ssh/",
        "/.gnupg",
        "/.aws",
        "/.config/gh",
        "/library/keychains",
        ".env",
        "id_rsa",
        "id_ed25519",
        ".aws/credentials",
        ".willdeep/credentials",
        "vault.key",
        "vault.enc",
        ".kube/config",
        ".docker/config.json",
        "/etc/shadow",
        "private_key",
        "private key",
        ".pem",
        ".p12",
        ".pfx",
    ];
    if SENSITIVE_PATHS
        .iter()
        .any(|marker| normalized.contains(marker))
    {
        return true;
    }
    let head = normalized.split_whitespace().next().unwrap_or_default();
    matches!(
        head,
        "env" | "printenv" | "set" | "security" | "op" | "pass" | "gpg" | "ssh-add"
    ) || normalized.contains("security find-generic-password")
        || normalized.contains("security find-internet-password")
}

fn reviewed_subagent_denial(command: &str, reason: &str) -> ToolError {
    ToolError::ApprovalDenied(format!(
        "subagent command was not authorized ({reason}). Report this exact command to the parent: {command}\nThe parent may ask the human, then respawn profile=\"ops_runner\" with target_command set to the identical command. Do not decorate, rewrite, or substitute it."
    ))
}

fn rule_carries_credentials(rule: &str) -> bool {
    command_carries_credentials(
        rule.strip_prefix(COMMAND_SIGNATURE_PREFIX)
            .unwrap_or(rule)
            .trim(),
    )
}

fn contains_sensitive_command(command: &str) -> bool {
    let uppercase = command.to_ascii_uppercase();
    ["API_KEY", "TOKEN=", "SECRET=", "PASSWORD=", "AUTHORIZATION"]
        .iter()
        .any(|marker| uppercase.contains(marker))
}

fn truncate_utf8_bytes(mut value: String, limit: usize) -> String {
    if value.len() <= limit {
        return value;
    }
    let mut end = limit;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    value
}

fn escape_user_answer(answer: &str) -> String {
    answer
        .trim()
        .chars()
        .take(8_000)
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn truncate_bytes(value: String, limit: usize) -> String {
    if value.len() <= limit {
        return value;
    }
    let mut boundary = limit;
    while !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    format!("{}\n[output truncated]", &value[..boundary])
}

fn git_output(output: std::process::Output, limit: usize) -> Result<String, ToolError> {
    if !output.status.success() {
        return Err(ToolError::Io(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        )));
    }
    Ok(truncate_bytes(
        String::from_utf8_lossy(&output.stdout).into_owned(),
        limit,
    ))
}

/// Which worker profile is built for this failing command, if any. Matched on
/// the shape of the command line, not on the failure text: a `cargo test` that
/// fails to compile and one that fails an assertion both land in the same
/// place, and the worker is the one that reads the difference.
fn delegable_failure_profile(command: &str) -> Option<&'static str> {
    let lowered = command.to_ascii_lowercase();
    const TEST_MARKERS: &[&str] = &[
        "cargo test",
        "cargo nextest",
        "go test",
        "npm test",
        "yarn test",
        "pnpm test",
        "pytest",
        "rspec",
        "bundle exec rspec",
        "jest",
        "vitest",
        "xcodebuild test",
        "swift test",
        "gradle test",
        "./gradlew test",
        "mvn test",
    ];
    const BUILD_MARKERS: &[&str] = &[
        "cargo build",
        "cargo check",
        "cargo clippy",
        "go build",
        "go vet",
        "tsc",
        "npm run build",
        "yarn build",
        "pnpm build",
        "make",
        "cmake",
        "xcodebuild build",
        "swift build",
        "mypy",
        "ruff",
        "eslint",
    ];
    if TEST_MARKERS.iter().any(|marker| lowered.contains(marker)) {
        return Some("test_fixer");
    }
    if BUILD_MARKERS.iter().any(|marker| lowered.contains(marker)) {
        return Some("build_fixer");
    }
    None
}

/// The hint appended to a delegable failure. Deliberately a suggestion with a
/// ready-made recipe rather than an automatic spawn: the parent still owns the
/// decision, but the cost of delegating drops to one tool call.
fn delegation_hint(profile: &str, command: &str) -> String {
    format!(
        "\n\n<delegation-hint profile=\"{profile}\">\nThis failure is a good fit for the `{profile}` worker. \
Spawn it with a task packet: goal, the relevant files you already know about, the failing assertions as known_facts, \
and verifier.command = {command:?}. The worker fixes and re-verifies on its own; only a verified pass or an \
exhausted attempt budget comes back to you.\n</delegation-hint>"
    )
}

/// 围栏拦下之后贴给模型看的话。写清楚「哪一档、能写哪儿、能不能联网」，模型才
/// 有可能自己改到工作区里去、或者走逃生口请人放行，而不是把同一条命令再试三遍。
fn sandbox_denial_hint(sandbox: &SandboxSpec, network: bool) -> String {
    let roots = if sandbox.writable_roots.is_empty() {
        "（这一档什么都不许写）".to_owned()
    } else {
        sandbox
            .writable_roots
            .iter()
            .map(|root| root.display().to_string())
            .collect::<Vec<_>>()
            .join("、")
    };
    if network {
        return format!(
            "\n\n<sandbox-denied>\n这条命令看起来需要联网，而当前围栏断网（不是命令本身写错了）。\n\
当前档位只允许写入：{roots}；网络：断。\n\
如果它确实必须联网，用 network: true 重新调用 run_command，用户会被询问是否放行这条命令；\n\
能不联网完成（本地缓存、离线模式）就优先那样做。\n</sandbox-denied>"
        );
    }
    format!(
        "\n\n<sandbox-denied>\n这条命令看起来是被 OS 级写入围栏拦下的，不是命令本身写错了。\n\
当前档位只允许写入：{roots}\n\
优先把写入目标改到允许范围内。确实必须写别处时，如实告诉用户被拦的路径，并说明只有两条路：\n\
1. 用户把审批档位切到 full-access（TUI 里 Shift+Tab），这一档不套围栏，立即生效；\n\
2. 用户把该路径加进配置 agent.sandbox_writable_roots，重启会话后生效。\n\
用 ask_user 征得同意不会改变围栏——用户选完档位或改完配置之前，同一条命令重试仍会被拦。\n</sandbox-denied>"
    )
}

#[cfg(windows)]
pub(crate) const SHELL_PROGRAM: &str = "powershell.exe";
#[cfg(not(windows))]
pub(crate) const SHELL_PROGRAM: &str = "/bin/sh";

#[cfg(windows)]
pub(crate) fn platform_shell(command: &str) -> Command {
    let mut process = Command::new("powershell.exe");
    process.args(["-NoProfile", "-NonInteractive", "-Command", command]);
    process
}

#[cfg(not(windows))]
pub(crate) fn platform_shell(command: &str) -> Command {
    let mut process = Command::new(SHELL_PROGRAM);
    process.args([crate::sandbox::SHELL_COMMAND_FLAG, command]);
    process
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SearchMode {
    #[default]
    Literal,
    Map,
}

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    mode: SearchMode,
    max_results: Option<usize>,
}

#[derive(Deserialize)]
struct OutputPageArgs {
    id: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct ListSkillsArgs {
    query: Option<String>,
}
#[derive(Deserialize)]
struct ReadSkillArgs {
    name: String,
    resource: Option<String>,
}

#[derive(Deserialize)]
struct ListMcpToolsArgs {
    query: Option<String>,
    max_results: Option<usize>,
}

#[derive(Deserialize)]
struct CallMcpToolArgs {
    name: String,
    arguments: serde_json::Value,
}

#[derive(Deserialize)]
struct GrepArgs {
    pattern: String,
    path: Option<String>,
    include: Option<String>,
    case_sensitive: Option<bool>,
    max_results: Option<usize>,
}

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
    max_bytes: Option<usize>,
}

#[derive(Deserialize)]
struct ListDirectoryArgs {
    path: Option<String>,
}

#[derive(Deserialize)]
struct CommandArgs {
    command: String,
    cwd: Option<String>,
    timeout_seconds: Option<u64>,
    label: Option<String>,
    run_in_background: Option<bool>,
    #[serde(default)]
    preview: bool,
    /// 网络围栏的逃生口：围栏断网时，模型声明这条命令必须联网，由人放行。
    network: Option<bool>,
}

#[derive(Deserialize)]
struct JobOutputArgs {
    job_id: String,
    tail_lines: Option<usize>,
    #[serde(default)]
    wait_seconds: Option<u64>,
}

#[derive(Deserialize)]
struct JobIDArgs {
    job_id: String,
}

#[derive(Deserialize)]
struct AskUserArgs {
    question: String,
    options: Option<Vec<String>>,
    multi_select: Option<bool>,
}

#[derive(Deserialize)]
struct CreateWorktreeArgs {
    branch: String,
}

fn sanitize_branch(value: &str) -> Result<String, ToolError> {
    let value = value.trim();
    if value.is_empty()
        || value.starts_with('-')
        || value.contains("..")
        || value
            .chars()
            .any(|c| c.is_whitespace() || "~^:?*[\\".contains(c))
    {
        return Err(ToolError::Io(std::io::Error::other(
            "invalid Git branch name",
        )));
    }
    Ok(value.to_owned())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyStatusArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WebSearchArgs {
    query: String,
    count: Option<usize>,
}

#[derive(Deserialize)]
struct WebFetchArgs {
    url: String,
    method: Option<String>,
    body: Option<String>,
    content_type: Option<String>,
    max_chars: Option<usize>,
}

#[derive(Deserialize)]
struct CreateArgs {
    path: String,
    content: String,
}

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    old_string: String,
    new_string: String,
    replace_all: Option<bool>,
    expected_version: Option<String>,
}

#[cfg(test)]
mod job_control_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod view_image_tests;
