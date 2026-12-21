//! Bounded external worker execution in a host-prepared task directory.
//! Only a complete, successful final answer is eligible for verification.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;

use crate::agent::{AgentError, AgentEvent, EventSink};
use crate::types::Usage;

use super::runner::WorkerFacts;

// JSONL may include substantial tool output. Never surface that transcript.
const MAX_TRANSCRIPT_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const DEFAULT_TIMEOUT_SECONDS: u64 = 300;

pub const VALID_AGY_MODES: &[&str] = &["plan", "accept-edits", "auto"];
pub const VALID_AGY_EFFORTS: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgySubagentConfig {
    pub model: Option<String>,
    pub mode: Option<String>,
    pub effort: Option<String>,
    pub agent: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexSubagentConfig {
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeSubagentConfig {
    pub model: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalSubagentExecutor {
    Agy(AgySubagentConfig),
    Codex(CodexSubagentConfig),
    Claude(ClaudeSubagentConfig),
}

impl ExternalSubagentExecutor {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Agy(_) => "agy",
            Self::Codex(_) => "codex",
            Self::Claude(_) => "claude",
        }
    }

    pub fn model(&self) -> Option<&str> {
        match self {
            Self::Agy(cfg) => cfg.model.as_deref(),
            Self::Codex(cfg) => cfg.model.as_deref(),
            Self::Claude(cfg) => cfg.model.as_deref(),
        }
    }

    pub fn resolve_binary(&self) -> Option<PathBuf> {
        match self {
            Self::Agy(_) => resolve_agy_binary(),
            Self::Codex(_) => resolve_codex_binary(),
            Self::Claude(_) => resolve_claude_binary(),
        }
    }
}

pub fn validate_agy_mode(mode: &str) -> Result<(), String> {
    if VALID_AGY_MODES.contains(&mode) {
        Ok(())
    } else {
        Err(format!(
            "unsupported agy mode '{mode}' (expected one of: {})",
            VALID_AGY_MODES.join(", ")
        ))
    }
}

pub fn validate_agy_effort(effort: &str) -> Result<(), String> {
    if VALID_AGY_EFFORTS.contains(&effort) {
        Ok(())
    } else {
        Err(format!(
            "unsupported agy effort '{effort}' (expected one of: {})",
            VALID_AGY_EFFORTS.join(", ")
        ))
    }
}

pub fn resolve_agy_binary() -> Option<PathBuf> {
    resolve_binary_in("agy", std::env::var_os("PATH").as_deref())
}

pub fn resolve_codex_binary() -> Option<PathBuf> {
    resolve_binary_in("codex", std::env::var_os("PATH").as_deref())
}

pub fn resolve_claude_binary() -> Option<PathBuf> {
    resolve_binary_in("claude", std::env::var_os("PATH").as_deref())
}

// Never run a relative PATH entry or a shell shim on Windows.
fn resolve_binary_in(name: &str, path_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let executable = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(path_env?)
        .filter(|dir| dir.is_absolute())
        .filter_map(|dir| dir.join(&executable).canonicalize().ok())
        .find(|path| path.is_file() && executable_permissions(path))
}

#[cfg(unix)]
fn executable_permissions(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable_permissions(_path: &Path) -> bool {
    true
}

pub(crate) fn build_agy_args(
    config: &AgySubagentConfig,
    fallback_model: Option<&str>,
    allow_writes: bool,
    timeout_seconds: Option<u64>,
) -> Vec<String> {
    // `auto` is the explicit AGY full-execution mode. The host still confines
    // the process to the staged directory and only imports an approved write
    // set, so enabling command execution does not grant the worker project
    // access. Read-only packets keep file writes denied even in auto mode.
    let effective_mode = match config.mode.as_deref() {
        Some("auto") => "auto",
        Some("plan") => "plan",
        Some("accept-edits") if allow_writes => "accept-edits",
        _ if allow_writes => "accept-edits",
        _ => "plan",
    };
    let mut deny = vec!["mcp(*)", "read_url(*)", "execute_url(*)"];
    if effective_mode != "auto" {
        deny.push("command(*)");
    }
    if !allow_writes || effective_mode == "plan" {
        deny.push("write_file(*)");
    }
    let settings = serde_json::json!({
        "allowNonWorkspaceAccess": false,
        "toolPermission": "request-review",
        "permissions": {"deny": deny},
    });
    let mut args = vec![
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--sandbox".to_owned(),
        "--disable-slash-commands".to_owned(),
        "--mode".to_owned(),
        effective_mode.to_owned(),
        "--settings".to_owned(),
        settings.to_string(),
    ];
    if let Some(model) = config.model.as_deref().or(fallback_model)
        && !model.trim().is_empty()
    {
        args.push("--model".to_owned());
        args.push(model.trim().to_owned());
    }
    if let Some(effort) = config.effort.as_deref()
        && !effort.trim().is_empty()
    {
        args.push("--effort".to_owned());
        args.push(effort.trim().to_owned());
    }
    if let Some(agent) = config.agent.as_deref()
        && !agent.trim().is_empty()
    {
        args.push("--agent".to_owned());
        args.push(agent.trim().to_owned());
    }
    if let Some(seconds) = timeout_seconds.filter(|value| *value > 0) {
        args.push("--print-timeout".to_owned());
        args.push(format!("{seconds}s"));
    }
    args
}

fn build_codex_args(config: &CodexSubagentConfig, allow_writes: bool) -> Vec<String> {
    // The task directory intentionally contains no .git and is never trusted
    // permanently. No user-configured hooks, connectors or nested delegation.
    let mut args = vec![
        "exec".to_owned(),
        "--ephemeral".to_owned(),
        "--skip-git-repo-check".to_owned(),
        "--ignore-user-config".to_owned(),
        "--json".to_owned(),
        "--sandbox".to_owned(),
        if allow_writes {
            "workspace-write".to_owned()
        } else {
            "read-only".to_owned()
        },
    ];
    for setting in [
        // No inherited AGENTS.md instructions from a stage or its parents.
        "project_doc_max_bytes=0",
        "mcp_servers={}",
        "features.hooks=false",
        "features.apps=false",
        "features.plugins=false",
        "features.browser_use=false",
        "features.computer_use=false",
        "features.multi_agent=false",
        "features.multi_agent_v2=false",
        r#"web_search="disabled""#,
        "sandbox_workspace_write.network_access=false",
        "sandbox_workspace_write.exclude_tmpdir_env_var=true",
        "sandbox_workspace_write.exclude_slash_tmp=true",
    ] {
        args.push("-c".to_owned());
        args.push(setting.to_owned());
    }
    if let Some(model) = &config.model {
        args.push("--model".to_owned());
        args.push(model.clone());
    }
    // Never include the prompt in argv, even when it starts with a dash.
    args.push("-".to_owned());
    args
}

fn build_claude_args(config: &ClaudeSubagentConfig, allow_writes: bool) -> Vec<String> {
    // Non-interactive print mode reads the prompt from stdin, disables hooks/
    // project settings/MCP/shell tools, and bounds file edits to the staged dir.
    let mut args = vec![
        "--print".to_owned(),
        "--output-format".to_owned(),
        "json".to_owned(),
        "--no-session-persistence".to_owned(),
        "--disable-slash-commands".to_owned(),
        "--strict-mcp-config".to_owned(),
        "--setting-sources".to_owned(),
        String::new(),
        "--permission-mode".to_owned(),
        if allow_writes {
            "acceptEdits".to_owned()
        } else {
            "plan".to_owned()
        },
        "--tools".to_owned(),
        if allow_writes {
            "Read,Glob,Grep,Edit,Write".to_owned()
        } else {
            "Read,Glob,Grep".to_owned()
        },
        "--disallowedTools".to_owned(),
        "Bash,WebFetch,WebSearch,Agent,Task,NotebookEdit".to_owned(),
    ];
    if let Some(model) = &config.model {
        args.push("--model".to_owned());
        args.push(model.clone());
    }
    args
}

fn validate_option(value: Option<&str>) -> Result<(), AgentError> {
    if let Some(value) = value
        && (value.is_empty()
            || value.len() > 256
            || value.trim() != value
            || value.starts_with('-')
            || value.chars().any(char::is_control))
    {
        return Err(AgentError::SubagentBlocked(
            "invalid external worker option".to_owned(),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum ExternalAccess {
    StagedFiles { allow_writes: bool },
    TextOnly,
}

fn restrict_automation_tools(
    args: &mut Vec<String>,
    config: &ExternalSubagentExecutor,
) -> Result<(), AgentError> {
    let invalid =
        || AgentError::SubagentBlocked("cannot restrict external automation tools".into());
    match config {
        ExternalSubagentExecutor::Claude(_) => {
            let tools = args
                .iter()
                .position(|s| s == "--tools")
                .ok_or_else(invalid)?;
            args.get_mut(tools + 1).ok_or_else(invalid)?.clear();
        }
        ExternalSubagentExecutor::Codex(_) => {
            // The final dash reads the task on stdin.
            let stdin = args.pop().filter(|s| s == "-").ok_or_else(invalid)?;
            args.extend([
                "-c".into(),
                "features.shell_tool=false".into(),
                "-c".into(),
                "features.unified_exec=false".into(),
                stdin,
            ]);
        }
        ExternalSubagentExecutor::Agy(_) => {
            let settings = args
                .iter()
                .position(|s| s == "--settings")
                .ok_or_else(invalid)?;
            let data = args.get_mut(settings + 1).ok_or_else(invalid)?;
            let mut value: Value = serde_json::from_str(data).map_err(|_| invalid())?;
            let deny = value["permissions"]["deny"]
                .as_array_mut()
                .ok_or_else(invalid)?;
            deny.extend(["read_file(*)", "list_dir(*)", "search(*)"].map(Value::from));
            *data = value.to_string();
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn external_command(
    binary: &Path,
    workspace: &Path,
    project: &Path,
    sandbox: &crate::sandbox::SandboxSpec,
    config: &ExternalSubagentExecutor,
    fallback_model: Option<&str>,
    access: ExternalAccess,
    prompt: &str,
    remaining: Duration,
) -> Result<Command, AgentError> {
    validate_option(config.model())?;
    let allow_writes = matches!(access, ExternalAccess::StagedFiles { allow_writes: true });
    let mut args = match config {
        ExternalSubagentExecutor::Agy(cfg) => {
            if cfg.model.is_none() {
                validate_option(fallback_model)?;
            }
            validate_option(cfg.agent.as_deref())?;
            if let Some(mode) = &cfg.mode {
                validate_agy_mode(mode).map_err(AgentError::SubagentBlocked)?;
            }
            if let Some(effort) = &cfg.effort {
                validate_agy_effort(effort).map_err(AgentError::SubagentBlocked)?;
            }
            build_agy_args(
                cfg,
                fallback_model,
                allow_writes,
                Some(remaining.as_secs().max(1)),
            )
        }
        // A native provider's model name is not a Codex or Claude CLI model override.
        ExternalSubagentExecutor::Codex(cfg) => build_codex_args(cfg, allow_writes),
        ExternalSubagentExecutor::Claude(cfg) => build_claude_args(cfg, allow_writes),
    };
    if matches!(access, ExternalAccess::TextOnly) {
        restrict_automation_tools(&mut args, config)?;
    }
    if !sandbox.allows_network() || sandbox.policy == crate::sandbox::SandboxPolicy::ReadOnly {
        return Err(AgentError::SubagentBlocked(
            "external CLI not allowed by the inherited sandbox".into(),
        ));
    }
    if matches!(config, ExternalSubagentExecutor::Agy(_)) {
        // agy 1.6 treats --print as an option with a required prompt value. Keep
        // the prompt out of the reusable option template and append it after all
        // flags so a following option cannot be consumed as the prompt.
        args.push("--print".to_owned());
        args.push(prompt.to_owned());
    }
    let mut command = if sandbox.policy.is_enforcing() {
        let spec = crate::sandbox::SandboxSpec::new(sandbox.policy, [workspace.to_owned()])
            .with_network(sandbox.network);
        let prefix = spec.program_prefix().ok_or_else(|| {
            AgentError::SubagentBlocked("external worker sandbox unavailable".into())
        })?;
        let mut wrapped = Command::new(&prefix[0]);
        wrapped.args(&prefix[1..]).arg(binary);
        wrapped
    } else {
        Command::new(binary)
    };
    command.args(args).current_dir(workspace).env_clear();
    // External CLIs authenticate through their own local sign-in. Do not
    // inherit WillDeep credentials, GIT_DIR, PWD, API keys or preload hooks.
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "SystemRoot",
        "TMPDIR",
        "TEMP",
        "TMP",
        "LANG",
        "LC_ALL",
    ] {
        if let Some(value) = std::env::var_os(key) {
            if !matches!(key, "LANG" | "LC_ALL")
                && Path::new(&value)
                    .canonicalize()
                    .is_ok_and(|p| p.starts_with(project))
            {
                return Err(AgentError::SubagentBlocked(
                    "external CLI environment points into the project".into(),
                ));
            }
            command.env(key, value);
        }
    }
    if matches!(config, ExternalSubagentExecutor::Codex(_))
        && let Some(home) = std::env::var_os("CODEX_HOME")
    {
        if !Path::new(&home).is_absolute()
            || Path::new(&home)
                .canonicalize()
                .ok()
                .is_none_or(|p| p.starts_with(project))
        {
            return Err(AgentError::SubagentBlocked("unsafe Codex home".into()));
        }
        command.env("CODEX_HOME", home);
    }
    if matches!(config, ExternalSubagentExecutor::Claude(_))
        && let Some(home) = std::env::var_os("CLAUDE_CONFIG_DIR")
    {
        if !Path::new(&home).is_absolute()
            || Path::new(&home)
                .canonicalize()
                .ok()
                .is_none_or(|p| p.starts_with(project))
        {
            return Err(AgentError::SubagentBlocked(
                "unsafe Claude config dir".into(),
            ));
        }
        command.env("CLAUDE_CONFIG_DIR", home);
    }
    if let Some(path) = std::env::var_os("PATH") {
        let dirs = std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute())
            .filter_map(|dir| dir.canonicalize().ok())
            .filter(|dir| !dir.starts_with(workspace) && !dir.starts_with(project));
        let path = std::env::join_paths(dirs)
            .map_err(|_| AgentError::SubagentBlocked("invalid external PATH".into()))?;
        command.env("PATH", path);
    }
    Ok(command)
}

fn usage(value: &Value) -> Option<Usage> {
    let input = value["input_tokens"].as_u64()?;
    let output = value["output_tokens"].as_u64()?;
    Some(Usage {
        input_tokens: Some(input),
        output_tokens: Some(output),
        total_tokens: Some(
            value["total_tokens"]
                .as_u64()
                .unwrap_or_else(|| input.saturating_add(output)),
        ),
        cache_read_tokens: value["cached_input_tokens"]
            .as_u64()
            .or_else(|| value["cache_read_input_tokens"].as_u64())
            .or_else(|| value["cache_read_tokens"].as_u64()),
        ..Usage::default()
    })
}

fn agy_stream_input(prompt: &str) -> Vec<u8> {
    let mut line = serde_json::json!({
        "event": "user",
        "message": {
            "role": "user",
            "content": [{"type": "text", "text": prompt}],
        },
    })
    .to_string();
    line.push('\n');
    line.into_bytes()
}

fn parse_agy_result_envelope(envelope: &Value) -> Option<(String, Option<Usage>)> {
    if envelope["status"] != "SUCCESS" || !(envelope["error"].is_null() || envelope["error"] == "")
    {
        return None;
    }
    if envelope["finished_reason"]
        .as_str()
        .is_some_and(|reason| matches!(reason, "print_timeout" | "error"))
    {
        return None;
    }
    Some((
        envelope["response"].as_str()?.to_owned(),
        usage(&envelope["usage"]),
    ))
}

fn parse_agy(bytes: &[u8]) -> Option<(String, Option<Usage>)> {
    if let Ok(envelope) = serde_json::from_slice::<Value>(bytes)
        && envelope.get("event").is_none()
    {
        return parse_agy_result_envelope(&envelope);
    }
    let mut terminal = None;
    for line in std::str::from_utf8(bytes).ok()?.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if terminal.is_some() {
            return None;
        }
        let event: Value = serde_json::from_str(line).ok()?;
        match event["event"].as_str()? {
            "result" => terminal = Some(parse_agy_result_envelope(&event["result"])?),
            _ => {}
        }
    }
    terminal
}

fn parse_codex(bytes: &[u8]) -> Option<(String, Option<Usage>)> {
    let mut started = false;
    let mut answer = None;
    let mut terminal = None;
    for line in std::str::from_utf8(bytes).ok()?.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if terminal.is_some() {
            return None;
        }
        let event: Value = serde_json::from_str(line).ok()?;
        match event["type"].as_str()? {
            "thread.started" if !started => {}
            // Codex can emit a pre-turn metadata warning for private model
            // IDs. Never treat a top-level error, a failed turn or another
            // pre-turn item as a successful response.
            "item.completed"
                if !started
                    && event["item"]["type"] == "error"
                    && event["item"]["message"].as_str().is_some_and(|text| {
                        text.starts_with("Model metadata for ")
                            && text.contains("not found. Defaulting to fallback metadata")
                    }) => {}
            "turn.started" if !started => started = true,
            "item.completed" if started => {
                let item = &event["item"];
                answer = if item["type"] == "agent_message"
                    && (item["phase"].is_null() || item["phase"] == "final_answer")
                {
                    Some(item["text"].as_str()?.to_owned())
                } else {
                    None
                };
            }
            "item.started" | "item.updated" if started => answer = None,
            "turn.completed" if started => terminal = Some(usage(&event["usage"])),
            // Reject errors, failed, repeated, and out-of-order turns.
            _ => return None,
        }
    }
    Some((answer?, terminal?))
}

fn parse_claude(bytes: &[u8]) -> Option<(String, Option<Usage>)> {
    let parsed: Value = serde_json::from_slice(bytes).ok()?;
    let envelope = match &parsed {
        Value::Object(_) => &parsed,
        Value::Array(items) => items.iter().rev().find(|item| item["type"] == "result")?,
        _ => return None,
    };
    if envelope["type"] != "result"
        || envelope["subtype"] != "success"
        || envelope["is_error"].as_bool() == Some(true)
    {
        return None;
    }
    Some((
        envelope["result"].as_str()?.to_owned(),
        usage(&envelope["usage"]),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_external_subagent(
    binary: &Path,
    workspace: &Path,
    project: &Path,
    sandbox: &crate::sandbox::SandboxSpec,
    ledger: Option<&crate::usage_ledger::UsageLedgerScope>,
    config: &ExternalSubagentExecutor,
    fallback_model: Option<&str>,
    access: ExternalAccess,
    system_prompt: &str,
    brief: &str,
    timeout_seconds: Option<u64>,
    execution_deadline: Option<tokio::time::Instant>,
    _agent_id: uuid::Uuid,
    sink: Arc<dyn EventSink>,
) -> Result<(String, WorkerFacts), AgentError> {
    if !binary.is_absolute() || !workspace.is_absolute() {
        return Err(AgentError::SubagentBlocked(
            "external workers require absolute executable and working directory paths".into(),
        ));
    }
    let name = config.name();
    let timeout = Duration::from_secs(timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS));
    let deadline = tokio::time::Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| AgentError::SubagentBlocked("invalid external worker timeout".into()))?;
    let deadline = execution_deadline.map_or(deadline, |outer| outer.min(deadline));
    let remaining = || {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(AgentError::Subagent(format!("{name} subagent timed out")));
        }
        Ok(remaining)
    };
    let prompt = if system_prompt.trim().is_empty() {
        brief.to_owned()
    } else {
        format!("{system_prompt}\n\n{brief}")
    };
    let command = external_command(
        binary,
        workspace,
        project,
        sandbox,
        config,
        fallback_model,
        access,
        &prompt,
        remaining()?,
    )?;

    use crate::usage_ledger::{ModelCall, Outcome, UsageKind};
    if let Some(scope) = ledger {
        scope
            .check_budget()
            .map_err(AgentError::TeamBudgetBlocked)?;
        if scope.shared_budget_context().is_some() {
            return Err(AgentError::SubagentBlocked(
                "external CLI cannot enforce the shared token cap".into(),
            ));
        }
    }
    let mut meter = ledger.map_or_else(ModelCall::inert, |scope| {
        scope.begin(
            UsageKind::Subagent,
            Some(crate::provider::ProviderIdentity {
                provider: name.to_owned(),
                model: config.model().unwrap_or("default").to_owned(),
                local: false,
            }),
        )
    });
    sink.emit(AgentEvent::TurnStarted { turn: 1 }).await;
    sink.emit(AgentEvent::ModelRequestStarted).await;
    let stdin_payload = match config {
        ExternalSubagentExecutor::Agy(_) => agy_stream_input(&prompt),
        ExternalSubagentExecutor::Codex(_) | ExternalSubagentExecutor::Claude(_) => {
            prompt.into_bytes()
        }
    };
    let output = crate::execution::run_piped_command(
        command,
        &stdin_payload,
        remaining()?,
        MAX_TRANSCRIPT_BYTES,
    )
    .await
    .map_err(|error| {
        let reason = if error.kind() == std::io::ErrorKind::TimedOut {
            "timed out".to_owned()
        } else {
            format!("I/O error: {error}")
        };
        meter.settle(None, Outcome::Error);
        AgentError::Subagent(format!("{name} subagent {reason}"))
    })?;

    // Neither stderr nor raw JSONL is safe: both may contain echoed prompts,
    // command output, credentials or private intermediate reasoning.
    let (report, usage) = match config {
        ExternalSubagentExecutor::Agy(_) => parse_agy(&output.stdout),
        ExternalSubagentExecutor::Codex(_) => parse_codex(&output.stdout),
        ExternalSubagentExecutor::Claude(_) => parse_claude(&output.stdout),
    }
    .ok_or_else(|| {
        meter.settle(None, Outcome::Error);
        AgentError::Subagent(format!(
            "{name} did not return a complete successful result ({})",
            output.status
        ))
    })?;
    let valid = output.status.success()
        && !report.trim().is_empty()
        && report.trim().len() <= MAX_OUTPUT_BYTES;
    meter.settle(
        usage.as_ref(),
        if valid { Outcome::Ok } else { Outcome::Error },
    );
    let sequence = if let Some(usage) = usage {
        sink.emit_sequenced(AgentEvent::Usage {
            usage,
            model: config.model().map(str::to_owned),
        })
        .await
    } else {
        None
    };
    meter.finish(sequence);
    if !output.status.success() {
        return Err(AgentError::Subagent(format!(
            "{name} subagent failed ({})",
            output.status
        )));
    }
    let report = report.trim();
    if report.is_empty() || report.len() > MAX_OUTPUT_BYTES {
        return Err(AgentError::Subagent(format!(
            "{name} subagent returned an empty or oversized report"
        )));
    }
    let report = crate::judge::redact_credentials_preserving_layout(
        &crate::judge::redact_shell_output(report),
    );
    Ok((
        report,
        WorkerFacts {
            turns: 1,
            ..WorkerFacts::default()
        },
    ))
}

/// Tool output is never imported for an automation. The caller supplies an
/// approved text packet and receives only a final report and metered usage.
/// Keep this separate from conversational intent: a scheduled operation never
/// constitutes the per-request user consent required by Ask.
#[allow(clippy::too_many_arguments)]
pub async fn automation_text(
    policy: &super::ExternalAgents,
    kind: super::ExternalKind,
    model: Option<&str>,
    project: &Path,
    sandbox: &crate::sandbox::SandboxSpec,
    ledger: &crate::usage_ledger::UsageLedgerScope,
    system: &str,
    data: &str,
    timeout_secs: u64,
) -> Result<(String, String, Option<Usage>), AgentError> {
    use super::{DelegationMode, external_stage::ExternalStage};
    use std::sync::OnceLock;

    #[derive(Default)]
    struct Meter(OnceLock<Usage>);
    #[async_trait::async_trait]
    impl EventSink for Meter {
        async fn emit(&self, event: AgentEvent) {
            if let AgentEvent::Usage { usage, .. } = event {
                let _ = self.0.set(usage);
            }
        }
    }

    let blocked = |why: &str| AgentError::SubagentBlocked(why.into());
    if policy.mode(kind.name()) != DelegationMode::Auto {
        return Err(blocked(
            "automatic external delegation is not enabled for this executor",
        ));
    }
    if !sandbox.policy.is_enforcing() || !sandbox.allows_network() {
        return Err(blocked(
            "external automation requires an isolated, network-enabled worker",
        ));
    }
    let mut binding = policy.binding(kind);
    if let Some(name) = model {
        super::ExternalAgents::validate_model(name).map_err(AgentError::SubagentBlocked)?;
        let slot = match &mut binding {
            ExternalSubagentExecutor::Agy(cli) => &mut cli.model,
            ExternalSubagentExecutor::Codex(cli) => &mut cli.model,
            ExternalSubagentExecutor::Claude(cli) => &mut cli.model,
        };
        *slot = Some(name.to_owned());
    }
    let stage = ExternalStage::prepare(project, &[], None).map_err(AgentError::SubagentBlocked)?;
    let binary = binding
        .resolve_binary()
        .filter(|path| !path.starts_with(project))
        .ok_or_else(|| blocked("approved external executor unavailable outside the project"))?;
    let meter = Arc::new(Meter::default());
    // No files are staged and there is deliberately no stage.apply(). The
    // ordinary executor scopes its OS writable roots to this empty directory.
    let (report, _) = run_external_subagent(
        &binary,
        stage.path(),
        project,
        sandbox,
        Some(ledger),
        &binding,
        None,
        ExternalAccess::TextOnly,
        system,
        data,
        Some(timeout_secs),
        None,
        uuid::Uuid::new_v4(),
        meter.clone(),
    )
    .await?;
    Ok((
        report,
        binding.model().unwrap_or("default").to_owned(),
        meter.0.get().cloned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_auto_mode_allows_read_only_commands_but_not_writes() {
        let cfg = AgySubagentConfig {
            model: Some("gemini-4-pro".into()),
            mode: Some("auto".into()),
            effort: Some("high".into()),
            agent: Some("research".into()),
        };
        let readonly_args = build_agy_args(&cfg, None, false, Some(60));
        for pair in [
            ["--input-format", "stream-json"],
            ["--output-format", "stream-json"],
            ["--mode", "auto"],
            ["--model", "gemini-4-pro"],
            ["--effort", "high"],
            ["--agent", "research"],
            ["--print-timeout", "60s"],
        ] {
            assert!(readonly_args.windows(2).any(|w| w == pair));
        }
        assert!(!readonly_args.iter().any(|arg| arg == "--print"));
        assert!(readonly_args.contains(&"--sandbox".to_owned()));
        assert!(readonly_args.contains(&"--disable-slash-commands".to_owned()));
        let settings = readonly_args
            .windows(2)
            .find(|w| w[0] == "--settings")
            .unwrap();
        let settings: Value = serde_json::from_str(&settings[1]).unwrap();
        let denied = settings["permissions"]["deny"].as_array().unwrap();
        for rule in ["mcp(*)", "write_file(*)"] {
            assert!(denied.iter().any(|v| v == rule));
        }
        assert!(!denied.iter().any(|v| v == "command(*)"));
        assert!(!denied.iter().any(|v| v == "unsandboxed(*)"));
        let write_args = build_agy_args(&cfg, None, true, Some(60));
        assert!(write_args.windows(2).any(|w| w == ["--mode", "auto"]));
        let accept_edits = AgySubagentConfig {
            mode: Some("accept-edits".into()),
            ..cfg.clone()
        };
        let write_args = build_agy_args(&accept_edits, None, true, Some(60));
        assert!(
            write_args
                .windows(2)
                .any(|w| w == ["--mode", "accept-edits"])
        );
    }

    #[test]
    fn codex_argv_is_bounded_and_model_cannot_be_a_flag() {
        let config = CodexSubagentConfig {
            model: Some("test-model".into()),
        };
        for (writes, sandbox) in [(false, "read-only"), (true, "workspace-write")] {
            let args = build_codex_args(&config, writes);
            assert_eq!(args.first().unwrap(), "exec");
            assert_eq!(args.last().unwrap(), "-");
            assert!(args.windows(2).any(|w| w == ["--sandbox", sandbox]));
            assert!(args.windows(2).any(|w| w == ["--model", "test-model"]));
            assert!(args.iter().any(|v| v == "--ignore-user-config"));
            assert!(args.iter().any(|v| v == "mcp_servers={}"));
            assert!(args.iter().any(|v| v == "project_doc_max_bytes=0"));
            assert!(!args.iter().any(|v| v.contains("bypass")));
        }
        for invalid in ["--sandbox", " name", "", "a\nb"] {
            let config = ExternalSubagentExecutor::Codex(CodexSubagentConfig {
                model: Some(invalid.into()),
            });
            assert!(
                external_command(
                    Path::new("codex"),
                    Path::new("."),
                    Path::new("."),
                    &crate::sandbox::SandboxSpec::new(crate::sandbox::SandboxPolicy::Off, []),
                    &config,
                    None,
                    ExternalAccess::StagedFiles { allow_writes: true },
                    "",
                    Duration::from_secs(30),
                )
                .is_err()
            );
        }
    }

    #[test]
    fn automation_packets_disable_local_tools_separately_from_staged_assignments() {
        let claude = ClaudeSubagentConfig { model: None };
        let mut args = build_claude_args(&claude, false);
        restrict_automation_tools(&mut args, &ExternalSubagentExecutor::Claude(claude)).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["--tools", ""]));
        let codex = CodexSubagentConfig { model: None };
        let mut args = build_codex_args(&codex, false);
        restrict_automation_tools(&mut args, &ExternalSubagentExecutor::Codex(codex)).unwrap();
        assert!(args.contains(&"features.shell_tool=false".into()));
        assert_eq!(args.last().unwrap(), "-");
        let agy = AgySubagentConfig::default();
        let mut args = build_agy_args(&agy, None, false, None);
        restrict_automation_tools(&mut args, &ExternalSubagentExecutor::Agy(agy)).unwrap();
        assert!(
            args.iter()
                .any(|arg| arg.contains("read_file(*)") && arg.contains("command(*)"))
        );
    }

    #[test]
    fn codex_can_warn_about_private_model_metadata_before_the_turn() {
        let transcript = r#"{"type":"thread.started","thread_id":"test"}
{"type":"item.completed","item":{"type":"error","message":"Model metadata for `fixture` not found. Defaulting to fallback metadata; this can degrade performance and cause issues."}}
{"type":"turn.started"}
{"type":"item.completed","item":{"type":"agent_message","text":"fixture-report"}}
{"type":"turn.completed","usage":{"input_tokens":16,"output_tokens":3,"cached_input_tokens":0}}"#;
        let (report, usage) = parse_codex(transcript.as_bytes()).unwrap();
        assert_eq!(report, "fixture-report");
        assert_eq!(usage.unwrap().total_tokens, Some(19));
        let other = transcript.replace("Model metadata for", "Authentication failed for");
        assert!(parse_codex(other.as_bytes()).is_none());
    }

    #[test]
    fn rejects_ambiguous_or_incomplete_execution() {
        let partial = r#"{"type":"turn.started"}
{"type":"item.completed","item":{"type":"agent_message","text":"not verified"}}"#;
        for suffix in [
            "",
            "not json",
            r#"{"type":"turn.failed"}"#,
            r#"{"type":"error"}"#,
            "{\"type\":\"turn.completed\"}\n{\"type\":\"turn.started\"}",
        ] {
            assert!(parse_codex(format!("{partial}\n{suffix}").as_bytes()).is_none());
        }
        let commentary = r#"{"type":"turn.started"}
{"type":"item.completed","item":{"type":"agent_message","phase":"commentary","text":"working"}}
{"type":"turn.completed"}"#;
        assert!(parse_codex(commentary.as_bytes()).is_none());
        for status in ["WAITING", "INTERRUPTED", "ERROR", "RUNNING", "CANCELED"] {
            let event = serde_json::json!({"status": status, "response": "looks fine"});
            assert!(parse_agy(event.to_string().as_bytes()).is_none());
            let stream = serde_json::json!({"event": "result", "result": event});
            assert!(parse_agy(stream.to_string().as_bytes()).is_none());
        }
        let timed_out_stream = serde_json::json!({
            "event": "result",
            "result": {"status": "SUCCESS", "response": "partial", "finished_reason": "print_timeout"}
        });
        assert!(parse_agy(timed_out_stream.to_string().as_bytes()).is_none());
        let trailing_stream = format!(
            "{}\n{}\n",
            serde_json::json!({"event": "result", "result": {"status": "SUCCESS", "response": "ok"}}),
            serde_json::json!({"event": "step_update"})
        );
        assert!(parse_agy(trailing_stream.as_bytes()).is_none());
        for bad in [
            r#"{"type":"result","subtype":"error_max_turns","is_error":true,"result":"nope"}"#,
            r#"{"type":"result","subtype":"success","is_error":true,"result":"nope"}"#,
            r#"{"type":"assistant","result":"missing terminal"}"#,
        ] {
            assert!(parse_claude(bad.as_bytes()).is_none());
        }
    }

    #[test]
    fn claude_argv_is_bounded_and_parses_result_usage() {
        let config = ClaudeSubagentConfig {
            model: Some("sonnet".into()),
        };
        let ro = build_claude_args(&config, false);
        assert!(ro.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert!(ro.windows(2).any(|w| w == ["--tools", "Read,Glob,Grep"]));
        assert!(ro.windows(2).any(|w| w == ["--model", "sonnet"]));
        assert!(ro.iter().any(|v| v == "--strict-mcp-config"));
        assert!(ro.iter().any(|v| v == "--no-session-persistence"));
        let rw = build_claude_args(&config, true);
        assert!(
            rw.windows(2)
                .any(|w| w == ["--permission-mode", "acceptEdits"])
        );
        assert!(
            rw.windows(2)
                .any(|w| w == ["--tools", "Read,Glob,Grep,Edit,Write"])
        );
        let raw = r#"{"type":"result","subtype":"success","is_error":false,"result":"claude-ok","usage":{"input_tokens":12,"output_tokens":4,"cache_read_input_tokens":7}}"#;
        let (report, usage) = parse_claude(raw.as_bytes()).unwrap();
        assert_eq!(report, "claude-ok");
        let usage = usage.unwrap();
        assert_eq!(usage.total_tokens, Some(16));
        assert_eq!(usage.cache_read_tokens, Some(7));
    }
}

#[cfg(all(test, unix))]
mod process_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Events(Mutex<Vec<AgentEvent>>);

    #[async_trait::async_trait]
    impl EventSink for Events {
        async fn emit(&self, event: AgentEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    struct Fixture {
        dir: PathBuf,
        bin: PathBuf,
        events: Arc<Events>,
    }

    impl Fixture {
        fn new(script: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("willdeep-ext-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let bin = dir.join("worker");
            std::fs::write(&bin, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self {
                dir,
                bin,
                events: Arc::default(),
            }
        }

        async fn run(
            &self,
            config: &ExternalSubagentExecutor,
            timeout: u64,
        ) -> Result<(String, WorkerFacts), AgentError> {
            run_external_subagent(
                &self.bin,
                &self.dir,
                &self.dir,
                &crate::sandbox::SandboxSpec::new(crate::sandbox::SandboxPolicy::Off, []),
                None,
                config,
                Some("native-model"),
                ExternalAccess::StagedFiles {
                    allow_writes: false,
                },
                "BOUNDARY",
                "TASK_BRIEF",
                Some(timeout),
                None,
                uuid::Uuid::new_v4(),
                self.events.clone(),
            )
            .await
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn executes_agy_subagent_and_redacts_credentials() {
        let fixture = Fixture::new(
            r#"cat >stdin.txt
printf '%s\n' '{"event":"init","conversation_id":"test"}'
printf '%s\n' '{"event":"result","result":{"status":"SUCCESS","response":"report\nAPI_KEY=super-secret-value","usage":{"input_tokens":17,"output_tokens":6}}}'"#,
        );
        let executor = ExternalSubagentExecutor::Agy(AgySubagentConfig::default());
        let (report, facts) = fixture.run(&executor, 10).await.unwrap();
        assert_eq!(facts.turns, 1);
        assert_eq!(report, "report\nAPI_KEY=[REDACTED]");
        let stdin_raw = std::fs::read_to_string(fixture.dir.join("stdin.txt")).unwrap();
        let stdin_json: Value = serde_json::from_str(stdin_raw.trim()).unwrap();
        assert_eq!(stdin_json["event"], "user");
        assert_eq!(stdin_json["message"]["role"], "user");
        assert_eq!(
            stdin_json["message"]["content"][0]["text"],
            "BOUNDARY\n\nTASK_BRIEF"
        );
    }

    #[tokio::test]
    async fn codex_forwards_terminal_report_and_usage_only() {
        let fixture = Fixture::new(
            r#"cat >stdin.txt
printf '%s\n' "$@" >args.txt
[ -z "${OPENAI_API_KEY:-}${GIT_DIR:-}${WILLDEEP_HOME:-}" ]
echo 'private diagnostic' >&2
echo '{"type":"thread.started","thread_id":"fixture"}'
echo '{"type":"turn.started"}'
echo '{"type":"item.completed","item":{"type":"command_execution","aggregated_output":"private"}}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"preliminary"}}'
echo '{"type":"item.completed","item":{"type":"agent_message","text":"done"}}'
echo '{"type":"turn.completed","usage":{"input_tokens":15,"output_tokens":3,"cached_input_tokens":9}}'"#,
        );
        let executor = ExternalSubagentExecutor::Codex(CodexSubagentConfig::default());
        let (report, _) = fixture.run(&executor, 10).await.unwrap();
        assert_eq!(report, "done");
        let args = std::fs::read_to_string(fixture.dir.join("args.txt")).unwrap();
        assert!(!args.contains("native-model"));
        assert!(!args.contains("TASK_BRIEF"));
        assert!(args.contains("--sandbox\nread-only\n"));
        assert_eq!(
            std::fs::read_to_string(fixture.dir.join("stdin.txt")).unwrap(),
            "BOUNDARY\n\nTASK_BRIEF"
        );
        let events = fixture.events.0.lock().unwrap();
        let [
            AgentEvent::TurnStarted { turn: 1 },
            AgentEvent::ModelRequestStarted,
            AgentEvent::Usage { usage, model },
        ] = events.as_slice()
        else {
            panic!("worker lifecycle events missing");
        };
        assert_eq!(usage.total_tokens, Some(18));
        assert_eq!(usage.cache_read_tokens, Some(9));
        assert!(model.is_none());
    }

    #[tokio::test]
    async fn unsuccessful_or_oversized_answers_are_not_reports() {
        let config = ExternalSubagentExecutor::Agy(AgySubagentConfig::default());
        for (response, status) in [
            ("failure".to_owned(), 42),
            (" ".to_owned(), 0),
            ("x".repeat(MAX_OUTPUT_BYTES + 1), 0),
        ] {
            let fixture = Fixture::new(
                "cat >/dev/null\ncat response.json\necho 'private error' >&2\nexit $(cat code)",
            );
            std::fs::write(
                fixture.dir.join("response.json"),
                serde_json::json!({"status":"SUCCESS","response":response}).to_string(),
            )
            .unwrap();
            std::fs::write(fixture.dir.join("code"), status.to_string()).unwrap();
            let error = fixture.run(&config, 10).await.unwrap_err();
            assert!(!error.to_string().contains("private error"));
        }
    }

    #[tokio::test]
    async fn agy_subagent_enforces_timeout() {
        let fixture = Fixture::new("cat >/dev/null\n/bin/sleep 30");
        let config = ExternalSubagentExecutor::Agy(AgySubagentConfig::default());
        let error = fixture.run(&config, 1).await.unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error}");
    }

    #[tokio::test]
    async fn cancelling_codex_also_cancels_its_child() {
        let fixture = Arc::new(Fixture::new(
            "cat >/dev/null\n(/bin/sleep 1; touch leaked) &\ntouch ready\nwait",
        ));
        let worker = fixture.clone();
        let task = tokio::spawn(async move {
            let config = ExternalSubagentExecutor::Codex(CodexSubagentConfig::default());
            worker.run(&config, 30).await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !fixture.dir.join("ready").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!fixture.dir.join("leaked").exists());
    }
}
