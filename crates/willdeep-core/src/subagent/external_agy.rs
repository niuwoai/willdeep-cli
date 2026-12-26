//! External CLI worker execution in a host-prepared workspace.
//! Only a complete, successful final answer is eligible for a successful report.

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

impl AgySubagentConfig {
    fn mode_for(&self, access: ExternalAccess) -> &str {
        match access {
            ExternalAccess::Workspace | ExternalAccess::Automation => {
                self.mode.as_deref().unwrap_or("auto")
            }
            ExternalAccess::StagedFiles | ExternalAccess::TextOnly => "plan",
        }
    }
}

fn build_agy_args(
    config: &AgySubagentConfig,
    fallback_model: Option<&str>,
    access: ExternalAccess,
    timeout_seconds: Option<u64>,
) -> Vec<String> {
    let effective_mode = config.mode_for(access);
    let auto = effective_mode == "auto";
    let mut deny = vec!["mcp(*)"];
    if effective_mode == "plan" {
        deny.extend([
            "command(*)",
            "write_file(*)",
            "read_url(*)",
            "execute_url(*)",
        ]);
    }
    let settings = serde_json::json!({
        "allowNonWorkspaceAccess": false,
        "toolPermission": if auto { "always-proceed" } else { "request-review" },
        "permissions": {"deny": deny},
    });
    let mut args = vec![
        "--input-format".to_owned(),
        "stream-json".to_owned(),
        "--output-format".to_owned(),
        "stream-json".to_owned(),
        "--disable-slash-commands".to_owned(),
        "--mode".to_owned(),
        effective_mode.to_owned(),
        "--settings".to_owned(),
        settings.to_string(),
    ];
    // The write-enabled automation route is used only for the host's
    // implementation step. Ordinary AGY conversations keep their own format.
    if matches!(access, ExternalAccess::Automation) {
        args.extend([
            "--json-schema".to_owned(),
            serde_json::json!({
                "type":"object","additionalProperties":false,
                "required":["summary","tests_run","tests_passed","blocked_reason"],
                "properties":{"summary":{"type":"string"},"tests_run":{"type":"string"},
                    "tests_passed":{"type":"boolean"},"blocked_reason":{"type":"string"}}
            })
            .to_string(),
        ]);
    }
    if auto {
        args.push("--dangerously-skip-permissions".to_owned());
    } else {
        args.push("--sandbox".to_owned());
    }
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
    // Codex applies its own sandbox to commands, not to its login and state
    // directories. Keep its sign-in without loading user hooks or connectors.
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
        "sandbox_workspace_write.network_access=true",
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
    // Let Claude Code resolve its own user-level provider and login on ordinary
    // jobs. Safe mode skips custom hooks, plugins and instructions. Never load
    // project/local settings or opt restricted packets into the user profile.
    let mut args = vec![
        "--print".to_owned(),
        "--output-format".to_owned(),
        "json".to_owned(),
        "--no-session-persistence".to_owned(),
        "--disable-slash-commands".to_owned(),
        "--strict-mcp-config".to_owned(),
        "--setting-sources".to_owned(),
        if allow_writes { "user" } else { "" }.to_owned(),
        "--permission-mode".to_owned(),
        if allow_writes {
            "bypassPermissions"
        } else {
            "plan"
        }
        .to_owned(),
    ];
    if allow_writes {
        args.push("--safe-mode".to_owned());
    } else {
        args.extend([
            "--tools".to_owned(),
            "Read,Glob,Grep".to_owned(),
            "--disallowedTools".to_owned(),
            "Bash,WebFetch,WebSearch,Agent,Task,NotebookEdit".to_owned(),
        ]);
    }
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
    StagedFiles,
    /// Full access to the prepared worker workspace. The external CLI owns its
    /// destructive-operation decision through its own permission mode.
    Workspace,
    /// Host sandbox required for unattended writers without a native sandbox.
    Automation,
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
    remaining: Duration,
) -> Result<(Command, Option<super::external_stage::ExternalStage>), AgentError> {
    validate_option(config.model())?;
    let allow_writes = matches!(
        access,
        ExternalAccess::Workspace | ExternalAccess::Automation
    );
    // Nesting Seatbelt prevents Codex from starting its own sandbox for shell
    // commands. Keep that sandbox, not a second wrapper around the CLI itself.
    let direct = allow_writes
        && match config {
            ExternalSubagentExecutor::Agy(cfg) => {
                matches!(access, ExternalAccess::Workspace) && cfg.mode_for(access) == "auto"
            }
            ExternalSubagentExecutor::Codex(_) => true,
            ExternalSubagentExecutor::Claude(_) => false,
        };
    let wrap = sandbox.policy.is_enforcing() && !direct;
    // Off reports network access as available even with a configured Deny.
    // A direct process cannot enforce such a restriction.
    if sandbox.policy == crate::sandbox::SandboxPolicy::ReadOnly
        || (sandbox.network == crate::sandbox::NetworkPolicy::Deny && (!wrap || !allow_writes))
    {
        return Err(AgentError::SubagentBlocked(
            "external CLI not allowed by the inherited network policy".into(),
        ));
    }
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
                access,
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
    // Only wrapped workspace jobs need a private writable temporary root.
    // Restricted jobs get only their staging directory, never the project.
    let mut scratch = None;
    let mut command = if wrap {
        let mut roots = vec![workspace.to_owned()];
        if allow_writes {
            let stage = super::external_stage::ExternalStage::prepare(workspace, &[], None)
                .map_err(AgentError::SubagentBlocked)?;
            if stage.path().starts_with(project) {
                return Err(AgentError::SubagentBlocked(
                    "external worker temporary directory is inside the project".into(),
                ));
            }
            roots.push(stage.path().to_owned());
            scratch = Some(stage);
        }
        let prefix = crate::sandbox::SandboxSpec::new(sandbox.policy, roots)
            .with_network(sandbox.network)
            .program_prefix(allow_writes)
            .ok_or_else(|| {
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
    if let Some(temp) = &scratch {
        for key in ["TMPDIR", "TMP", "TEMP"] {
            command.env(key, temp.path());
        }
    }
    Ok((command, scratch))
}

// Only return known categories. Even redacted stderr or a protocol error can
// contain the task, file contents, or the worker's intermediate reasoning.
fn failure_category(text: &str) -> &'static str {
    let text = text.to_ascii_lowercase();
    for (category, markers) in [
        (
            "permission denied",
            &[
                "permission denied",
                "was denied",
                "operation not permitted",
                "permission_denied",
            ][..],
        ),
        (
            "authentication failed",
            &[
                "unauthorized",
                "not logged in",
                "login required",
                "authentication failed",
                "authentication_error",
                "invalid api key",
                "incorrect api key",
                "invalid_api_key",
            ],
        ),
        (
            "model unavailable",
            &[
                "model_not_found",
                "unsupported model",
                "model is not supported",
            ],
        ),
        (
            "rate limited",
            &["rate limit", "quota exceeded", "resource_exhausted"],
        ),
        ("timeout", &["timeout", "timed out"]),
        (
            "invalid CLI arguments",
            &[
                "unknown flag",
                "unknown option",
                "unexpected argument",
                "invalid argument",
                "unrecognized option",
            ],
        ),
        (
            "connection failed",
            &[
                "connection refused",
                "connection failed",
                "could not connect",
                "error sending request",
                "stream disconnected",
                "failed to connect",
                "network is unreachable",
            ],
        ),
    ] {
        if markers.iter().any(|marker| text.contains(marker)) {
            return category;
        }
    }
    "unknown"
}

fn process_codex_diagnostic(bytes: &[u8]) -> String {
    // A previous command can print arbitrary error text. Attribute failures to
    // the terminal API event instead, without exposing any raw message.
    for line in bytes.rsplit(|b| *b == b'\n') {
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        match event["type"].as_str() {
            Some("turn.failed") => {
                return format!(
                    "turn.failed: {}",
                    failure_category(&event["error"].to_string())
                );
            }
            Some("error") => {
                return format!("error: {}", failure_category(&event["message"].to_string()));
            }
            Some("turn.completed") => return "turn.completed".into(),
            Some("turn.started") => return "missing terminal result".into(),
            _ => {}
        }
    }
    format!(
        "startup: {}",
        failure_category(&String::from_utf8_lossy(bytes))
    )
}

fn process_agy_diagnostic(bytes: &[u8]) -> String {
    let terminal = serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(|v| v.get("event").is_none())
        .or_else(|| {
            bytes.rsplit(|b| *b == b'\n').find_map(|line| {
                let mut event = serde_json::from_slice::<Value>(line).ok()?;
                match event["event"].as_str()? {
                    "result" => Some(event["result"].take()),
                    "error" => Some(event),
                    _ => None,
                }
            })
        });
    let Some(result) = terminal else {
        return "missing terminal result".into();
    };
    // Only known protocol values are safe to include in a diagnostic.
    const STATUSES: &[&str] = &["SUCCESS", "ERROR", "FAILED", "CANCELLED", "TIMEOUT"];
    const REASONS: &[&str] = &[
        "print_timeout",
        "error",
        "stop",
        "end_turn",
        "cancelled",
        "max_turns",
        "completed",
    ];
    let status = result["status"]
        .as_str()
        .filter(|s| STATUSES.contains(s))
        .unwrap_or("unknown");
    let reason = result["finished_reason"]
        .as_str()
        .filter(|s| REASONS.contains(s))
        .unwrap_or("unknown");
    let category = failure_category(&result["error"].to_string());
    format!("status={status}, finished_reason={reason}, error={category}")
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
    // In stream-json mode the CLI can put only prose in response and
    // the schema-constrained object in the separate terminal result.
    let report = match &envelope["structured_output"] {
        Value::Null => envelope["response"].as_str()?.to_owned(),
        value @ Value::Object(_) => value.to_string(),
        _ => return None,
    };
    Some((report, usage(&envelope["usage"])))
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
        if event["event"].as_str()? == "result" {
            terminal = Some(parse_agy_result_envelope(&event["result"])?);
        }
    }
    terminal
}

fn parse_codex(bytes: &[u8]) -> Result<(String, Option<Usage>), &'static str> {
    let mut thread_seen = false;
    let mut started = false;
    let mut answer = Err("missing final agent message");
    let mut terminal = None;
    for line in std::str::from_utf8(bytes)
        .map_err(|_| "invalid JSONL encoding")?
        .lines()
    {
        if line.trim().is_empty() {
            continue;
        }
        if terminal.is_some() {
            return Err("unexpected event after turn.completed");
        }
        let event: Value = serde_json::from_str(line).map_err(|_| "invalid JSONL event")?;
        let item = &event["item"];
        match event["type"].as_str().ok_or("missing event type")? {
            "thread.started" if !thread_seen && !started => thread_seen = true,
            // Codex exec emits configuration and deprecation notices as nonfatal
            // ErrorItems, distinct from the top-level ThreadErrorEvent. Never
            // import their text or accept a known startup failure as a notice.
            "item.completed" if !started && item["type"] == "error" => {
                let message = item["message"].as_str().ok_or("invalid error item")?;
                if message.trim().is_empty() || failure_category(message) != "unknown" {
                    return Err("reported a startup error");
                }
            }
            "turn.started" if !started => started = true,
            // Codex closes a pending plan on turn completion, sometimes after
            // emitting the final message. A plan is neither an answer nor work.
            "item.completed"
                if started && item["type"] == "todo_list" && item["items"].is_array() => {}
            "item.completed" if started && item["type"] == "agent_message" => {
                answer = if item["phase"].is_null() || item["phase"] == "final_answer" {
                    Ok(item["text"]
                        .as_str()
                        .ok_or("invalid agent message")?
                        .to_owned())
                } else {
                    Err("non-final message phase")
                };
            }
            "item.started" | "item.updated" | "item.completed" if started => {
                answer = Err("work without a subsequent answer");
            }
            "turn.completed" if started => terminal = Some(usage(&event["usage"])),
            "error" | "turn.failed" => return Err("reported an execution error"),
            _ if !started => return Err("unexpected event before turn.started"),
            _ => return Err("unexpected event during turn"),
        }
    }
    let usage = terminal.ok_or("missing turn.completed")?;
    Ok((answer?, usage))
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
    // The guard must outlive the subprocess, including cancellation and timeout.
    let (command, _scratch) = external_command(
        binary,
        workspace,
        project,
        sandbox,
        config,
        fallback_model,
        access,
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

    let failure = |reason: &str| {
        let stderr = failure_category(&String::from_utf8_lossy(&output.stderr));
        let detail = match config {
            ExternalSubagentExecutor::Agy(_) => process_agy_diagnostic(&output.stdout),
            ExternalSubagentExecutor::Codex(_) => process_codex_diagnostic(&output.stdout),
            ExternalSubagentExecutor::Claude(_) => {
                failure_category(&String::from_utf8_lossy(&output.stdout)).to_owned()
            }
        };
        AgentError::Subagent(format!(
            "{name} {reason} ({}, {detail}, stderr={stderr})",
            output.status
        ))
    };
    let incomplete = "did not return a complete successful result";
    let (report, usage) = match config {
        ExternalSubagentExecutor::Agy(_) => parse_agy(&output.stdout).ok_or(incomplete),
        ExternalSubagentExecutor::Codex(_) => parse_codex(&output.stdout),
        ExternalSubagentExecutor::Claude(_) => parse_claude(&output.stdout).ok_or(incomplete),
    }
    .map_err(|reason| {
        meter.settle(None, Outcome::Error);
        failure(reason)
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
        return Err(failure("subagent failed"));
    }
    let report = report.trim();
    if report.is_empty() {
        return Err(failure("subagent returned an empty report"));
    }
    if report.len() > MAX_OUTPUT_BYTES {
        return Err(failure("subagent returned an oversized report"));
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

/// Run an approved external executor directly against a prepared workspace
/// directory (read-only project inspection for triage/review, or isolated
/// worktree write access for autonomous issue delivery).
#[allow(clippy::too_many_arguments)]
pub async fn automation_workspace(
    policy: &super::ExternalAgents,
    kind: super::ExternalKind,
    model: Option<&str>,
    workdir: &Path,
    project: &Path,
    sandbox: &crate::sandbox::SandboxSpec,
    ledger: &crate::usage_ledger::UsageLedgerScope,
    allow_writes: bool,
    system: &str,
    data: &str,
    timeout_secs: u64,
) -> Result<(String, String, Option<Usage>), AgentError> {
    use super::DelegationMode;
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
    let binary = binding
        .resolve_binary()
        .filter(|path| !path.starts_with(project))
        .ok_or_else(|| blocked("approved external executor unavailable outside the project"))?;
    let meter = Arc::new(Meter::default());
    if !workdir.is_absolute() || workdir.starts_with(project) || project.starts_with(workdir) {
        return Err(blocked("automation requires a separate workspace"));
    }
    let access = if allow_writes {
        ExternalAccess::Automation
    } else {
        ExternalAccess::StagedFiles
    };
    let (report, _) = run_external_subagent(
        &binary,
        workdir,
        project,
        sandbox,
        Some(ledger),
        &binding,
        None,
        access,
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
    fn agy_prefers_terminal_structured_output_and_never_accepts_a_timeout() {
        let report = serde_json::json!({
            "summary":"done", "tests_run":"unit", "tests_passed":false, "blocked_reason":"failed"
        });
        let mut terminal = serde_json::json!({
            "status":"SUCCESS", "response":"See report", "structured_output":report
        });
        let stream = serde_json::json!({"event":"result","result":terminal});
        let (text, _) = parse_agy(stream.to_string().as_bytes()).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), report);
        terminal["finished_reason"] = "print_timeout".into();
        assert!(parse_agy_result_envelope(&terminal).is_none());
        terminal["finished_reason"] = Value::Null;
        terminal["structured_output"] = true.into();
        assert!(parse_agy_result_envelope(&terminal).is_none());
        terminal["structured_output"] = Value::Null;
        assert_eq!(
            parse_agy_result_envelope(&terminal).unwrap().0,
            "See report"
        );
    }

    #[test]
    fn agy_only_constrains_automation_implementation_reports() {
        let cfg = AgySubagentConfig::default();
        let args = build_agy_args(&cfg, None, ExternalAccess::Automation, None);
        let pair = args.windows(2).find(|w| w[0] == "--json-schema").unwrap();
        let schema: Value = serde_json::from_str(&pair[1]).unwrap();
        assert_eq!(
            schema["required"],
            serde_json::json!(["summary", "tests_run", "tests_passed", "blocked_reason"])
        );
        assert_eq!(schema["additionalProperties"], false);
        for access in [ExternalAccess::Workspace, ExternalAccess::StagedFiles] {
            assert!(
                !build_agy_args(&cfg, None, access, None)
                    .iter()
                    .any(|s| s == "--json-schema")
            );
        }
    }

    #[test]
    fn agy_auto_mode_allows_executor_commands_and_writes() {
        let cfg = AgySubagentConfig {
            model: Some("gemini-4-pro".into()),
            mode: Some("auto".into()),
            effort: Some("high".into()),
            agent: Some("research".into()),
        };
        let args = build_agy_args(&cfg, None, ExternalAccess::Workspace, Some(60));
        for pair in [
            ["--input-format", "stream-json"],
            ["--output-format", "stream-json"],
            ["--mode", "auto"],
            ["--model", "gemini-4-pro"],
            ["--effort", "high"],
            ["--agent", "research"],
            ["--print-timeout", "60s"],
        ] {
            assert!(args.windows(2).any(|w| w == pair));
        }
        assert!(!args.iter().any(|arg| arg == "--print"));
        assert!(!args.iter().any(|arg| arg == "--sandbox"));
        assert!(args.contains(&"--disable-slash-commands".to_owned()));
        assert!(args.contains(&"--dangerously-skip-permissions".to_owned()));
        let settings = args.windows(2).find(|w| w[0] == "--settings").unwrap();
        let settings: Value = serde_json::from_str(&settings[1]).unwrap();
        assert!(settings["allowNonWorkspaceAccess"] == false);
        assert_eq!(settings["toolPermission"], "always-proceed");
        assert_eq!(
            settings["permissions"]["deny"],
            serde_json::json!(["mcp(*)"])
        );
        let default_mode = AgySubagentConfig { mode: None, ..cfg };
        let args = build_agy_args(&default_mode, None, ExternalAccess::Workspace, None);
        assert!(args.windows(2).any(|w| w == ["--mode", "auto"]));
        assert!(!args.iter().any(|arg| arg == "--sandbox"));
        assert!(
            args.iter()
                .any(|arg| arg == "--dangerously-skip-permissions")
        );
        for mode in ["plan", "accept-edits"] {
            let cfg = AgySubagentConfig {
                mode: Some(mode.into()),
                ..Default::default()
            };
            let args = build_agy_args(&cfg, None, ExternalAccess::Workspace, None);
            assert!(args.windows(2).any(|w| w == ["--mode", mode]));
            assert!(args.iter().any(|arg| arg == "--sandbox"));
            assert!(
                !args
                    .iter()
                    .any(|arg| arg == "--dangerously-skip-permissions")
            );
        }
    }

    #[test]
    fn read_only_agy_does_not_inherit_workspace_auto_approval() {
        let config = AgySubagentConfig {
            mode: Some("auto".into()),
            ..Default::default()
        };
        for access in [ExternalAccess::StagedFiles, ExternalAccess::TextOnly] {
            let args = build_agy_args(&config, None, access, None);
            assert!(args.iter().any(|arg| arg == "--sandbox"));
            assert!(args.windows(2).any(|w| w == ["--mode", "plan"]));
            assert!(
                !args
                    .iter()
                    .any(|arg| arg == "--dangerously-skip-permissions")
            );
            let settings = args.windows(2).find(|w| w[0] == "--settings").unwrap();
            let settings: Value = serde_json::from_str(&settings[1]).unwrap();
            assert_eq!(settings["toolPermission"], "request-review");
            let deny = settings["permissions"]["deny"].as_array().unwrap();
            for rule in [
                "mcp(*)",
                "command(*)",
                "write_file(*)",
                "read_url(*)",
                "execute_url(*)",
            ] {
                assert!(deny.iter().any(|value| value == rule));
            }
        }
    }

    #[test]
    fn agy_failure_diagnostic_keeps_only_redacted_terminal_error() {
        let stream = format!(
            "{}\n{}\n",
            serde_json::json!({"event": "step_update", "text": "private intermediate output"}),
            serde_json::json!({
                "event": "result",
                "result": {
                    "status": "ERROR",
                    "finished_reason": "error",
                    "error": {"message": "git command was denied"},
                    "response": ""
                }
            })
        );
        let diagnostic = process_agy_diagnostic(stream.as_bytes());
        assert!(diagnostic.contains("status=ERROR"));
        assert!(diagnostic.contains("finished_reason=error"));
        assert!(diagnostic.contains("error=permission denied"));
        assert!(!diagnostic.contains("git command"));
        assert!(!diagnostic.contains("private intermediate output"));
        let private = "私有诊断".repeat(1024);
        let unknown = serde_json::json!({
            "status": private, "finished_reason": private,
            "error": {"message": private, "details": "private details"}
        });
        assert_eq!(
            process_agy_diagnostic(unknown.to_string().as_bytes()),
            "status=unknown, finished_reason=unknown, error=unknown"
        );
        assert_eq!(
            failure_category("Login required for private account"),
            "authentication failed"
        );
        assert_eq!(failure_category("request timed out"), "timeout");
    }

    #[test]
    fn codex_failure_uses_terminal_error_not_private_command_output() {
        let prefix = r#"{"type":"turn.started"}
{"type":"item.completed","item":{"type":"command_execution","aggregated_output":"permission denied: private"}}"#;
        assert_eq!(
            process_codex_diagnostic(prefix.as_bytes()),
            "missing terminal result"
        );
        for (message, category) in [
            ("stream disconnected before completion", "connection failed"),
            ("invalid_api_key", "authentication failed"),
            ("model_not_found", "model unavailable"),
            ("sensitive details", "unknown"),
        ] {
            let event = serde_json::json!({"type":"turn.failed", "error":{"message":message}});
            let failed = format!("{prefix}\n{event}\n");
            assert!(parse_codex(failed.as_bytes()).is_err());
            assert_eq!(
                process_codex_diagnostic(failed.as_bytes()),
                format!("turn.failed: {category}")
            );
        }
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
                    ExternalAccess::Workspace,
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
        let mut args = build_agy_args(&agy, None, ExternalAccess::TextOnly, None);
        restrict_automation_tools(&mut args, &ExternalSubagentExecutor::Agy(agy)).unwrap();
        let settings = args
            .windows(2)
            .find(|pair| pair[0] == "--settings")
            .unwrap();
        let settings: Value = serde_json::from_str(&settings[1]).unwrap();
        let denied = settings["permissions"]["deny"].as_array().unwrap();
        for rule in [
            "read_file(*)",
            "list_dir(*)",
            "search(*)",
            "command(*)",
            "write_file(*)",
            "read_url(*)",
            "execute_url(*)",
            "mcp(*)",
        ] {
            assert!(denied.iter().any(|value| value == rule), "{rule}");
        }
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions")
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
        assert_eq!(
            parse_codex(other.as_bytes()).unwrap_err(),
            "reported a startup error"
        );
    }

    #[test]
    fn codex_startup_notices_do_not_replace_the_final_message() {
        let transcript = r#"{"type":"thread.started","thread_id":"test"}
{"type":"item.completed","item":{"id":"item_0","type":"error","message":"Deprecated feature in private configuration"}}
{"type":"turn.started"}
{"type":"item.completed","item":{"type":"agent_message","phase":"commentary","text":"working"}}
{"type":"item.completed","item":{"type":"command_execution","aggregated_output":"private"}}
{"type":"item.completed","item":{"type":"agent_message","phase":"final_answer","text":"done"}}
{"type":"turn.completed","usage":{"input_tokens":14,"output_tokens":3}}"#;
        let (report, usage) = parse_codex(transcript.as_bytes()).unwrap();
        assert_eq!(report, "done");
        assert_eq!(usage.unwrap().total_tokens, Some(17));
    }

    #[test]
    fn codex_can_finish_a_todo_list_after_its_answer() {
        let transcript = r#"{"type":"turn.started"}
{"type":"item.started","item":{"id":"item_0","type":"todo_list","items":[]}}
{"type":"item.completed","item":{"type":"agent_message","phase":"final_answer","text":"done"}}
{"type":"item.completed","item":{"id":"item_0","type":"todo_list","items":[]}}
{"type":"turn.completed"}"#;
        assert_eq!(parse_codex(transcript.as_bytes()).unwrap().0, "done");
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
            assert!(parse_codex(format!("{partial}\n{suffix}").as_bytes()).is_err());
        }
        for invalid in [
            r#"{"type":"error","message":"private"}"#,
            r#"{"type":"turn.failed"}"#,
            r#"{"type":"turn.started"}"#,
            r#"{"type":"turn.completed"}"#,
            r#"{"type":"item.completed","item":{"type":"error","message":"authentication failed"}}"#,
            r#"{"type":"item.completed","item":{"type":"command_execution","aggregated_output":"private"}}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","phase":"commentary","text":"working"}}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","phase":"partial_answer","text":"partial"}}"#,
        ] {
            let transcript = format!("{partial}\n{invalid}\n{{\"type\":\"turn.completed\"}}");
            assert!(parse_codex(transcript.as_bytes()).is_err());
        }
        let no_answer = r#"{"type":"thread.started","thread_id":"test"}
{"type":"item.completed","item":{"type":"error","message":"a notice"}}
{"type":"turn.started"}
{"type":"item.completed","item":{"type":"todo_list","items":[]}}
{"type":"turn.completed"}"#;
        assert_eq!(
            parse_codex(no_answer.as_bytes()).unwrap_err(),
            "missing final agent message"
        );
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
        assert!(ro.windows(2).any(|w| w == ["--setting-sources", ""]));
        assert!(!ro.iter().any(|v| v == "--safe-mode"));
        let rw = build_claude_args(&config, true);
        assert!(rw.windows(2).any(|w| w == ["--setting-sources", "user"]));
        for flag in [
            "--safe-mode",
            "--strict-mcp-config",
            "--disable-slash-commands",
        ] {
            assert!(rw.iter().any(|arg| arg == flag));
        }
        assert!(
            rw.windows(2)
                .any(|w| w == ["--permission-mode", "bypassPermissions"])
        );
        assert!(!rw.iter().any(|value| value == "--disallowedTools"));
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
                ExternalAccess::StagedFiles,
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
    async fn auto_agy_and_codex_run_directly_in_workspace_unless_network_is_denied() {
        use crate::sandbox::{NetworkPolicy, SandboxPolicy, SandboxSpec};
        let fixture = Fixture::new(
            r#"[ -z "${WILLDEEP_HOME:-}${GIT_DIR:-}${OPENAI_API_KEY:-}${ANTHROPIC_API_KEY:-}" ]
               pwd -P"#,
        );
        let project = fixture.dir.canonicalize().unwrap().join("project");
        let workspace = project.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        for config in [
            ExternalSubagentExecutor::Agy(AgySubagentConfig::default()),
            ExternalSubagentExecutor::Agy(AgySubagentConfig {
                mode: Some("auto".into()),
                ..Default::default()
            }),
            ExternalSubagentExecutor::Codex(CodexSubagentConfig::default()),
        ] {
            let prepare = |policy, network| {
                let spec = SandboxSpec::new(policy, [project.clone()]).with_network(network);
                external_command(
                    &fixture.bin,
                    &workspace,
                    &project,
                    &spec,
                    &config,
                    None,
                    ExternalAccess::Workspace,
                    Duration::from_secs(10),
                )
            };
            for policy in [SandboxPolicy::WorkspaceWrite, SandboxPolicy::Off] {
                assert!(matches!(
                    prepare(policy, NetworkPolicy::Deny),
                    Err(AgentError::SubagentBlocked(_))
                ));
                let (mut command, scratch) = prepare(policy, NetworkPolicy::Allow).unwrap();
                assert!(scratch.is_none());
                let cmd = command.as_std();
                assert_eq!(cmd.get_program(), fixture.bin.as_os_str());
                let args: Vec<_> = cmd.get_args().map(|a| a.to_str().unwrap()).collect();
                if matches!(config, ExternalSubagentExecutor::Codex(_)) {
                    assert!(
                        args.windows(2)
                            .any(|w| w == ["--sandbox", "workspace-write"])
                    );
                    assert!(!args.contains(&"--dangerously-skip-permissions"));
                } else {
                    assert!(!args.contains(&"--sandbox"));
                    assert!(args.contains(&"--dangerously-skip-permissions"));
                }
                let output = command.output().await.unwrap();
                assert!(output.status.success());
                assert_eq!(
                    String::from_utf8_lossy(&output.stdout).trim(),
                    workspace.to_string_lossy()
                );
            }
            assert!(prepare(SandboxPolicy::ReadOnly, NetworkPolicy::Allow).is_err());
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn workspace_seatbelt_allows_private_scratch_and_pty_but_not_sibling_writes() {
        use crate::sandbox::{NetworkPolicy, SandboxPolicy, SandboxSpec};
        if !crate::sandbox::available() {
            return;
        }
        let fixture = Fixture::new(
            r#"exec /usr/bin/ruby -rpty -e '
            abort unless ENV.values_at("TMP", "TEMP", "TMPDIR").uniq.size == 1
            File.write(File.join(ENV.fetch("TMPDIR"), "worker.tmp"), "temp")
            begin
              File.write("../outside", "must be denied")
              abort "sibling write succeeded"
            rescue Errno::EPERM, Errno::EACCES
            end
            PTY.spawn("/usr/bin/true") { |r, w, pid| abort unless Process.wait2(pid).last.success? }
        '"#,
        );
        let project = fixture.dir.canonicalize().unwrap();
        let workspace = project.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let prepare = |config: &ExternalSubagentExecutor, access, network| {
            let sandbox = SandboxSpec::new(SandboxPolicy::WorkspaceWrite, [project.clone()])
                .with_network(network);
            external_command(
                &fixture.bin,
                &workspace,
                &project,
                &sandbox,
                config,
                None,
                access,
                Duration::from_secs(10),
            )
        };
        let agy = ExternalSubagentExecutor::Agy(AgySubagentConfig::default());
        let codex = ExternalSubagentExecutor::Codex(CodexSubagentConfig::default());
        let claude = ExternalSubagentExecutor::Claude(ClaudeSubagentConfig::default());
        for config in [&agy, &codex, &claude] {
            for access in [ExternalAccess::TextOnly, ExternalAccess::StagedFiles] {
                assert!(matches!(
                    prepare(config, access, NetworkPolicy::Deny),
                    Err(AgentError::SubagentBlocked(_))
                ));
                let (cmd, scratch) = prepare(config, access, NetworkPolicy::Allow).unwrap();
                assert!(scratch.is_none());
                assert_ne!(cmd.as_std().get_program(), fixture.bin.as_os_str());
                let args: Vec<_> = cmd
                    .as_std()
                    .get_args()
                    .map(|a| a.to_str().unwrap())
                    .collect();
                assert!(!args.iter().any(|arg| arg.contains("/dev/ptmx")));
                match config {
                    ExternalSubagentExecutor::Agy(_) => assert!(args.contains(&"--sandbox")),
                    ExternalSubagentExecutor::Codex(_) => {
                        assert!(args.windows(2).any(|w| w == ["--sandbox", "read-only"]));
                    }
                    ExternalSubagentExecutor::Claude(_) => {
                        assert!(args.windows(2).any(|w| w == ["--setting-sources", ""]));
                        assert!(args.windows(2).any(|w| w == ["--permission-mode", "plan"]));
                    }
                }
            }
        }
        let (mut command, guard) =
            prepare(&claude, ExternalAccess::Workspace, NetworkPolicy::Deny).unwrap();
        assert!(
            command
                .as_std()
                .get_args()
                .any(|arg| arg.to_string_lossy().contains("(deny network*)"))
        );
        let scratch = guard.as_ref().unwrap().path().to_owned();
        assert!(!scratch.starts_with(&project));
        assert!(!command.as_std().get_args().any(|arg| arg == "--sandbox"));
        let output = command.output().await.unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(scratch.join("worker.tmp").is_file());
        assert!(!project.join("outside").exists());
        drop(guard);
        assert!(!scratch.exists());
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
    async fn codex_success_event_cannot_override_a_failed_process() {
        let fixture = Fixture::new(
            r#"cat >/dev/null
printf '%s\n' '{"type":"thread.started","thread_id":"test"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"error","message":"private notice"}}'
printf '%s\n' '{"type":"turn.started"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","phase":"final_answer","text":"private answer"}}'
printf '%s\n' '{"type":"turn.completed"}'
exit 1"#,
        );
        let config = ExternalSubagentExecutor::Codex(CodexSubagentConfig::default());
        let error = fixture.run(&config, 10).await.unwrap_err().to_string();
        assert!(error.contains("codex subagent failed"));
        assert!(!error.contains("private"));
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
