//! The dispatch contract: what a trade is allowed to do, what the parent
//! hands it, and what the tool call carries. Everything here is data — no
//! scheduling, no execution — so both the catalog and the runner can depend
//! on it without depending on each other.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::provider::Provider;
use crate::routing::EscalationTicket;
use crate::subagent_worktree::SubagentWorktreePolicy;

/// What a trade may put through `run_command`.
///
/// A worker runs unattended: there is no approval card to show, so the shell
/// it gets has to be decided at dispatch time and never widened at runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum SubagentShell {
    /// No shell at all.
    None,
    /// Exactly the verifier command declared in the task packet, verbatim.
    VerifierOnly,
    /// No shell unless the task packet declares a verifier; when it does,
    /// only that exact command is available.
    VerifierOptional,
    /// Read-only `git` and nothing else. History questions — which commit
    /// introduced this, what did that commit change, how do two refs differ —
    /// cannot be answered by a fixed set of pre-baked git tools: the whole
    /// job is composing the query. Both halves of the rule matter: the head
    /// must be `git`, and the command must still pass the same static
    /// read-only classification every other command passes.
    ReadOnlyGit,
    /// Static read-only/bounded commands run directly. Ambiguous commands
    /// are reviewed by the configured safety judge in this worker's task
    /// context. Destructive or credential-sensitive commands are refused
    /// before the judge sees them.
    Reviewed,
    /// A reviewed shell that still requires a verifier in the task packet.
    ReviewedVerifierOnly,
    /// A reviewed shell whose verifier is optional.
    ReviewedVerifierOptional,
}

impl SubagentShell {
    pub(super) fn requires_verifier(self) -> bool {
        matches!(self, Self::VerifierOnly | Self::ReviewedVerifierOnly)
    }

    pub(super) fn uses_intelligent_review(self) -> bool {
        matches!(
            self,
            Self::Reviewed | Self::ReviewedVerifierOnly | Self::ReviewedVerifierOptional
        )
    }
}

/// Public trades shown to people and advertised in the tool schema.
///
/// Five responsibilities, mirroring macOS Xedit's `AgentWorkerRole`: 调查 /
/// 实现 / 验证 / 审查 / 运维. Legacy specialist IDs remain executable for
/// automatic routing and saved flows.
///
/// `deep` is deliberately absent. It used to be both a responsibility
/// ("complex investigation") and a model choice ("run the parent's expensive
/// model"); those are now separate axes — the responsibility is `generalist`,
/// the model is [`crate::WorkerTier::Expert`]. A trade list that doubles as a
/// price list makes every new responsibility cost a new model binding.
pub const PUBLIC_SUBAGENT_TRADES: [(&str, &str); 5] = [
    (
        "generalist",
        "investigation across files and repository state",
    ),
    ("implementer", "bounded coding"),
    ("tester", "tests and verification"),
    ("reviewer", "independent correctness and safety review"),
    ("ops_runner", "bounded command execution"),
];

pub const PUBLIC_SUBAGENT_IDS: [&str; 5] = [
    PUBLIC_SUBAGENT_TRADES[0].0,
    PUBLIC_SUBAGENT_TRADES[1].0,
    PUBLIC_SUBAGENT_TRADES[2].0,
    PUBLIC_SUBAGENT_TRADES[3].0,
    PUBLIC_SUBAGENT_TRADES[4].0,
];

pub fn public_trade_contract() -> String {
    let roles = PUBLIC_SUBAGENT_TRADES
        .iter()
        .map(|(id, purpose)| format!("{id} ({purpose})"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Public worker responsibilities: {roles}. Model tier is separate: standard, advanced, expert. Use the exact responsibility IDs from this catalog; legacy aliases are not public choices."
    )
}

pub fn public_profile_id(id: &str) -> Option<&'static str> {
    match id.trim().to_ascii_lowercase().as_str() {
        "scout" | "reader" | "generalist" | "log_inspector" | "git_detective" | "deep" => {
            Some("generalist")
        }
        "editor" | "implementer" | "test_fixer" | "build_fixer" => Some("implementer"),
        "tester" | "small_reviewer" => Some("tester"),
        "ops_runner" | "terminal_operator" => Some("ops_runner"),
        "security_guard" | "judge" | "reviewer" => Some("reviewer"),
        _ => None,
    }
}

/// How a profile is allowed to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum SubagentWriteScope {
    /// Read-only worker.
    None,
    /// Exactly one separately approved file (`editor`).
    SingleFile,
    /// The set of files declared in the task packet, approved as one set.
    FileSet,
    /// 声明了写文件集就能写，没声明就是只读。
    ///
    /// 给兜底通用工种用：一次含糊的请求可能只是查东西，也可能顺手要改一处，
    /// 事先分不出来。**没声明就没有写工具**——工具面按实际范围裁剪，不是先
    /// 给上再靠审批拦，否则「工具变多」就悄悄变成了「权限变大」。
    OptionalFileSet,
}

impl SubagentWriteScope {
    /// 这个工种**有可能**写。用于资格判断，不代表这一次真的能写。
    pub fn writes(self) -> bool {
        !matches!(self, Self::None)
    }

    /// 派工时必须带上已批准的写文件集，否则拒绝派发。
    ///
    /// 可选写范围不在此列：它没带就是只读，那是正常用法，不是配置错误。
    pub fn requires_declared_targets(self) -> bool {
        matches!(self, Self::SingleFile | Self::FileSet)
    }

    /// 给定这次派工是否带了已批准的目标，这一次到底能不能写。
    pub fn writes_this_run(self, has_targets: bool) -> bool {
        match self {
            Self::None => false,
            Self::SingleFile | Self::FileSet => true,
            Self::OptionalFileSet => has_targets,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSelection {
    #[default]
    RoundRobin,
    Random,
}

/// Model IDs are opaque: unlisted/private models remain valid, but malformed or
/// duplicate entries must never bias selection or reach a provider request.
pub fn validate_models(models: &[String]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for model in models {
        if model.is_empty()
            || model.trim() != model
            || model.len() > 256
            || model.chars().any(char::is_control)
        {
            return Err("models must contain 1 to 256 bytes without control characters or surrounding whitespace".into());
        }
        if !seen.insert(model) {
            return Err("models must not contain duplicates".into());
        }
    }
    Ok(())
}

/// Server names are opaque to the model but must survive exact lookup in the
/// registry; reject malformed or duplicate entries before a dispatch is saved.
pub fn validate_mcp_servers(names: &[String]) -> Result<(), String> {
    const MAX_SERVERS: usize = 32;
    if names.len() > MAX_SERVERS {
        return Err(format!("mcp_servers accepts at most {MAX_SERVERS} names"));
    }
    let mut seen = std::collections::HashSet::new();
    for name in names {
        if name.is_empty()
            || name.trim() != name
            || name.len() > 64
            || name.chars().any(char::is_control)
        {
            return Err(
                "mcp_servers names must be 1 to 64 bytes without control characters or surrounding whitespace"
                    .into(),
            );
        }
        if !seen.insert(name) {
            return Err("mcp_servers must not contain duplicates".into());
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct SubagentProfile {
    /// Immutable specialist definition used by this execution instance.
    pub definition: Option<crate::agent_definition::AgentDefinition>,
    pub definition_model_bound: bool,
    pub definition_binding: Option<crate::agent_definition::store::ModelBinding>,
    pub id: String,
    pub purpose: String,
    pub model: Option<String>,
    pub models: Vec<String>,
    pub model_selection: ModelSelection,
    pub provider: Arc<dyn Provider>,
    pub tool_names: Vec<String>,
    pub capability_prompt: String,
    pub max_turns: usize,
    pub context_window: u64,
    pub token_budget: Option<u64>,
    pub timeout_seconds: Option<u64>,
    pub max_consecutive_failures: usize,
    pub write_scope: SubagentWriteScope,
    pub worktree: SubagentWorktreePolicy,
    /// Byte cap on this profile's tool payloads. `None` keeps the main
    /// agent's generous defaults; small-window workers set it explicitly.
    pub tool_output_limit: Option<usize>,
    /// Attempt budget for verified runs when the packet does not override it.
    pub max_attempts: usize,
    /// What this trade may run in a shell.
    pub shell: SubagentShell,
    /// The relay prepends this trade's job prompt (`someim-32b-<trade>`), so
    /// the client must not send its own copy. The boundary paragraph — no
    /// user, no nesting, the report *is* the return value — is always sent:
    /// the server owns the trade, the client owns the边界.
    pub hosted_job_prompt: bool,
    /// Optional external CLI executor (e.g., Antigravity `agy`) that fulfills
    /// this subagent role instead of the built-in provider loop.
    pub external_executor: Option<super::external_agy::ExternalSubagentExecutor>,
}

/// The structured half of a dispatch: what the parent already knows, so the
/// worker does not spend its window rediscovering it.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct TaskPacket {
    pub goal: String,
    /// Skill whose body the runtime inlines into the worker's first message.
    /// Workers have no skill tools of their own — a worker that had to fetch
    /// its own instructions would spend its window doing it — so the parent
    /// names the skill and the runtime does the reading.
    #[serde(default)]
    pub skill: Option<String>,
    #[serde(default)]
    pub read_files: Vec<String>,
    /// Exact write allowlist for writing profiles. Kept separate from
    /// `read_files` so giving a worker enough context never grants it more
    /// authority. When absent, legacy `relevant_files` remains the write set
    /// for backwards compatibility.
    #[serde(default)]
    pub write_files: Vec<String>,
    /// Legacy combined read/write set. New callers should use `read_files`
    /// plus `write_files`; old packets retain their original semantics.
    #[serde(default)]
    pub relevant_files: Vec<String>,
    #[serde(default)]
    pub known_facts: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub verifier: Option<TaskVerifier>,
    #[serde(default)]
    pub max_attempts: Option<usize>,
    /// Air-gapped degradation: when a relevant file does not fit the inline
    /// budget, digest it through the worker's own cheap model (shard →
    /// per-chunk structured summary) instead of dropping it with an
    /// "omitted" marker. Off by default — it spends model calls, and that is
    /// the dispatcher's decision to make, not the runtime's.
    #[serde(default)]
    pub digest_oversized: Option<bool>,
}

impl TaskPacket {
    pub(super) fn inline_files(&self) -> Vec<String> {
        let mut files = Vec::new();
        for path in self
            .read_files
            .iter()
            .chain(self.write_files.iter())
            .chain(self.relevant_files.iter())
        {
            if !files.contains(path) {
                files.push(path.clone());
            }
        }
        files
    }

    fn requested_write_files(&self) -> Vec<String> {
        if self.write_files.is_empty() {
            self.relevant_files.clone()
        } else {
            self.write_files.clone()
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TaskVerifier {
    pub command: String,
    #[serde(default)]
    pub expected_exit_code: Option<i32>,
}

impl TaskVerifier {
    pub(super) fn expected_exit_code(&self) -> i32 {
        self.expected_exit_code.unwrap_or(0)
    }
}

/// Assigned by the trusted workflow host after the parent Agent's admission checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowDispatchIdentity {
    pub workflow_run_id: uuid::Uuid,
    pub node_instance_id: String,
    pub request_id: uuid::Uuid,
    pub agent_id: uuid::Uuid,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct SpawnAgentArgs {
    /// None keeps ordinary parent ownership; workflow workers still share the parent's team.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub workflow_owner: Option<willdeep_runtime_protocol::agent_team::WorkflowRunOwner>,
    pub prompt: String,
    pub label: Option<String>,
    pub profile: Option<String>,
    pub run_in_background: Option<bool>,
    pub target_file: Option<String>,
    /// Exact command requested after an unattended worker reported that AI
    /// review declined or was unavailable. Only `ops_runner` may receive it,
    /// and the parent must separately authorize the identical string.
    pub target_command: Option<String>,
    pub task: Option<TaskPacket>,
    pub escalation: Option<EscalationTicket>,
    /// 模型档位，与职责正交（`standard` / `advanced` / `expert`）。缺省走最便宜
    /// 那档；`expert` 与旧名 `deep` 一样需要升级票据。
    pub worker_tier: Option<String>,
    /// Explicit CLI selected for this one packet. No executable paths or extra flags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<super::ExternalKind>,
    /// Optional MCP server allowlist for this worker. Only profiles with the MCP
    /// gateway (currently `generalist`) may use it. Omit the field to keep the
    /// whole connected registry; pass an empty list to give the worker no MCP
    /// access at all. Names must exist in the current registry.
    #[serde(default)]
    pub mcp_servers: Option<Vec<String>>,
    /// Host-only ceilings for a workflow leaf; ordinary model calls cannot set these.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub execution_limits: Option<WorkflowExecutionLimits>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct WorkflowExecutionLimits {
    pub max_turns: Option<u64>,
    pub token_budget: Option<u64>,
    pub timeout_seconds: Option<u64>,
}

impl SpawnAgentArgs {
    /// Paths the parent is asking this worker to be allowed to modify: the
    /// packet's `write_files` for a file-set profile, the single `target_file`
    /// for the editor. Legacy packets fall back to `relevant_files`.
    pub(crate) fn requested_write_targets(&self, scope: SubagentWriteScope) -> Vec<String> {
        match scope {
            SubagentWriteScope::None => Vec::new(),
            SubagentWriteScope::SingleFile => self.target_file.clone().into_iter().collect(),
            // 可选写范围与文件集走同一条：**没写就是没写**，返回空表，上游据此
            // 把写工具摘掉。不要在这里给它补一个默认目标。
            SubagentWriteScope::FileSet | SubagentWriteScope::OptionalFileSet => {
                let mut files = self
                    .task
                    .as_ref()
                    .map(TaskPacket::requested_write_files)
                    .unwrap_or_default();
                if let Some(target) = &self.target_file
                    && !files.contains(target)
                {
                    files.push(target.clone());
                }
                files
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::validate_mcp_servers;

    #[test]
    fn validates_mcp_server_allowlists() {
        assert!(validate_mcp_servers(&[]).is_ok());
        assert!(validate_mcp_servers(&["docs".into(), "search".into()]).is_ok());
        assert!(validate_mcp_servers(&["".into()]).is_err());
        assert!(validate_mcp_servers(&[" docs".into()]).is_err());
        assert!(validate_mcp_servers(&["dup".into(), "dup".into()]).is_err());
        let many = (0..33).map(|index| format!("s{index}")).collect::<Vec<_>>();
        assert!(validate_mcp_servers(&many).is_err());
    }
}
