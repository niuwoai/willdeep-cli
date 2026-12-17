use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use uuid::Uuid;
use willdeep_core::{
    Message,
    mcp::{ScopedHelperError, ScopedStdioTools},
    provider::{Provider, build_provider},
    types::ToolCall,
};

use super::{
    Lease,
    disk::{Conversation, Role},
};

const MCP_SERVER: &str = "museterm";
const LIST_TABS: &str = "list_tabs";
const CREATE_MOBILE_TAB: &str = "create_mobile_tab";
const PERMITTED: &[&str] = &[LIST_TABS, "get_agent_state", "bind_agent"];
const OPTIONAL_READ_TOOLS: &[&str] = &["read_screen", "read_history", "read_commands", "wait_tab"];
const OPTIONAL_WRITE_TOOLS: &[&str] = &[
    "takeover_tab",
    "renew_tab_control",
    "resume_tab_control",
    "release_tab",
    "send_text",
    "send_key",
];
const ALL_OPTIONAL_TOOLS: &[&str] = &[
    "read_screen",
    "read_history",
    "read_commands",
    "wait_tab",
    "takeover_tab",
    "renew_tab_control",
    "resume_tab_control",
    "release_tab",
    "send_text",
    "send_key",
];
const TAB_SCOPED_TOOLS: &[&str] = &[
    "read_screen",
    "read_history",
    "read_commands",
    "wait_tab",
    "get_agent_state",
    "bind_agent",
    "takeover_tab",
    "renew_tab_control",
    "resume_tab_control",
    "release_tab",
    "send_text",
    "send_key",
];
/// The host-only tab lane requires `list_tabs` to be discovered and reaches
/// `create_mobile_tab` by direct call. The latter never enters the model catalog.
const TAB_CREATE_DIRECT: &[&str] = &[CREATE_MOBILE_TAB];
/// Per-step bounds inside one tab command. A list costs a handshake plus one
/// read; a create adds the Mac's own authorization step and a confirming read.
const TAB_LIST_TOTAL: Duration = Duration::from_secs(35);
const TAB_CREATE_TOTAL: Duration = Duration::from_secs(60);
const TAB_COMMAND_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_TAB_TITLE_CHARS: usize = 120;
const LEGACY_SYSTEM: &str = "You are the assistant in the MuseTerm mobile workspace. Use its tools to list terminal tabs, check agent state, and associate an existing tab with an agent. This does not grant terminal input. For questions about current tab counts or open tabs, always rely on the current turn's <live_museterm_tabs> snapshot or call list_tabs instead of repeating older chat history. Respond in the user's language.";
const BRAIN_SYSTEM: &str = "\
You are WillDeep, the Mac-side central brain controlling ONE bound MuseTerm terminal tab on behalf of the user chatting from their Android phone.

Rules & Safety:
1. You may ONLY inspect or operate the single bound tab UUID given in <bound_tab_context>. Never touch any other tab. (When asked how many tabs are currently open or what tabs exist, always rely on the fresh <live_museterm_tabs> section or call list_tabs instead of repeating stale counts from earlier conversation messages.)
2. If can_control_terminal is false, you can still inspect the tab (read_screen, read_history, read_commands, get_agent_state) and answer questions, but do NOT attempt write tools; tell the user concisely they can enable \"Allow controlling terminal tabs\" in MuseTerm Settings -> Mobile Access on their Mac.
3. Never blindly approve destructive or confirmation prompts (rm -rf, git reset --hard, kubectl delete, y/N, agent tool approval prompts). Instead, summarize what the terminal or agent is asking and ask the user on the phone to confirm explicitly.
4. Keep replies concise and mobile-friendly in the user's language (usually Chinese): lead with current directory, active agent/command status, key result, and any next question. Do not dump huge raw logs unless asked.

Playbook for operating the bound tab (when can_control_terminal is true):
- Check <bound_tab_context> first (it already has the latest screen and recent commands).
- Before sending input, call takeover_tab(tab: UUID).
- To switch directories: send_text(tab: UUID, text: \"cd <dir>\\r\") -> wait_tab(tab: UUID, seconds: 2) -> verify prompt/directory.
- To launch a CLI agent (agy, codex, claude, willdeep): cd if requested -> send_text(tab: UUID, text: \"<agent_cmd>\\r\") -> wait_tab(tab: UUID, seconds: 5) (repeat wait_tab if TUI is still starting) -> verify the agent TUI prompt is ready.
- To chat with an already-running CLI agent (agy/codex/claude/willdeep): send_text with the user's prompt -> send_key(tab: UUID, key: \"enter\") -> wait_tab(tab: UUID, seconds: 8) to inspect output/progress. If the agent is still thinking, wait once more or summarize current progress clearly.
- Lease handling: if an input or renew call reports natural expiry (release_reason=lease_expired, previous_owner_matches=true, human_intervened=false, can_auto_reacquire=true), call resume_tab_control(tab: UUID, lease_id: optional) once, then call read_screen/read_commands before deciding the next step — never blindly replay a command whose outcome is uncertain. If released due to agent_attached after launching an agent, call read_screen/wait_tab to confirm the agent is ready, then call takeover_tab again if you still need to send input. If released due to human_unlock or human_input (human_intervened=true), STOP sending input and ask the user before retaking control.
- Always call release_tab(tab: UUID) once your actions for this turn are finished so the Mac keyboard stays unlocked.";
const MODEL_ROUNDS: usize = 14;
const TOOLS_PER_ROUND: usize = 12;
const MAX_TOOL_OUTPUT_CHARS: usize = 8_000;
const MAX_ANSWER_CHARS: usize = 16_384;
const HISTORY_BUDGET_BYTES: usize = 128 * 1024;
const TURN_TIMEOUT: Duration = Duration::from_secs(240);

pub(super) struct Model {
    provider: Arc<dyn Provider>,
    home: PathBuf,
    helper: PathBuf,
    environment: BTreeMap<String, String>,
    /// The Runtime probes this in a supervised background task. A transport
    /// failure leaves it Unknown and is retried without delaying snapshots.
    tab_capability: Mutex<TabCapability>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabCapability {
    Unknown,
    Supported { terminal_control: bool },
    Unsupported,
}

#[derive(Default, Clone)]
pub(super) struct TabContextUpdate {
    pub(super) title: Option<String>,
    pub(super) directory: Option<String>,
    pub(super) agent_kind: Option<String>,
    pub(super) agent_activity: Option<String>,
}

pub(super) type ProgressSink = Arc<dyn Fn(String) + Send + Sync>;

fn progress_label_for_tool(name: &str) -> &'static str {
    match name {
        "takeover_tab" | "renew_tab_control" => "正在接管终端控制权…",
        "resume_tab_control" => "正在恢复终端控制权…",
        "send_text" => "正在向终端输入指令…",
        "send_key" => "正在向终端发送按键…",
        "wait_tab" => "正在等待终端 / Agent 响应…",
        "read_screen" | "read_history" | "read_commands" => "正在读取最新终端输出…",
        "get_agent_state" | "bind_agent" => "正在检查 Agent 运行状态…",
        "list_tabs" => "正在同步最新标签列表…",
        "release_tab" => "正在释放终端控制权并整理回复…",
        _ => "正在处理终端操作…",
    }
}

pub(super) struct TurnOutcome {
    pub(super) answer: String,
    pub(super) tab_update: Option<TabContextUpdate>,
}

impl Model {
    pub(super) async fn open(helper: &Path, home: &Path, provider_source: &Path) -> Result<Self> {
        ensure!(
            helper.is_absolute() && helper.is_file(),
            "mobile control requires an absolute MCP helper executable"
        );
        let helper = helper
            .canonicalize()
            .context("resolve mobile control MCP helper")?;
        let provider = load_provider(provider_source)?;
        let environment = helper_environment();
        // Opening the model performs no helper I/O. The Runtime owns the
        // cancellable background capability probe; snapshots read its cache.
        Ok(Self {
            provider,
            home: home.to_path_buf(),
            helper,
            environment,
            tab_capability: Mutex::new(TabCapability::Unknown),
        })
    }

    /// Snapshot projection never waits for a helper process.
    pub(super) fn terminal_tabs_supported(&self) -> bool {
        self.tab_capability
            .try_lock()
            .is_ok_and(|state| matches!(*state, TabCapability::Supported { .. }))
    }

    pub(super) fn terminal_control_supported(&self) -> bool {
        self.tab_capability.try_lock().is_ok_and(|state| {
            matches!(
                *state,
                TabCapability::Supported {
                    terminal_control: true
                }
            )
        })
    }

    pub(super) async fn probe_until_known(&self) {
        const RETRY: Duration = Duration::from_secs(30);
        loop {
            if self.probe().await != TabCapability::Unknown {
                return;
            }
            tokio::time::sleep(RETRY).await;
        }
    }

    /// Bounded, and never caches a transport failure as "unsupported": a slow Mac
    /// is retried on the next request rather than closed off for good.
    async fn probe(&self) -> TabCapability {
        let mut capability = self.tab_capability.lock().await;
        if matches!(*capability, TabCapability::Supported { .. }) {
            return *capability;
        }
        let found = tokio::time::timeout(
            TAB_COMMAND_TIMEOUT,
            Self::probe_tab_directory(&self.helper, &self.home, &self.environment),
        )
        .await
        .unwrap_or(TabCapability::Unknown);
        if found != TabCapability::Unknown {
            *capability = found;
        }
        found
    }

    async fn probe_tab_directory(
        helper: &Path,
        home: &Path,
        environment: &BTreeMap<String, String>,
    ) -> TabCapability {
        let Ok(tools) = ScopedStdioTools::connect_direct(
            MCP_SERVER,
            helper,
            home,
            environment,
            &[LIST_TABS],
            TAB_CREATE_DIRECT,
        )
        .await
        else {
            // Transport trouble says nothing about the Mac's feature set.
            return TabCapability::Unknown;
        };
        if tools.supports_terminal_tabs() {
            TabCapability::Supported {
                terminal_control: tools.supports_terminal_control(),
            }
        } else {
            TabCapability::Unsupported
        }
    }

    async fn tools(&self) -> Result<ScopedStdioTools, ScopedHelperError> {
        ScopedStdioTools::connect_with_optional(
            MCP_SERVER,
            &self.helper,
            &self.home,
            &self.environment,
            PERMITTED,
            ALL_OPTIONAL_TOOLS,
            &[],
        )
        .await
    }

    pub(super) fn tab_poller(&self) -> TabDirectoryPoller {
        TabDirectoryPoller {
            helper: self.helper.clone(),
            home: self.home.clone(),
            environment: self.environment.clone(),
            tools: None,
        }
    }

    pub(super) async fn terminal_tabs(
        &self,
        create: Option<Uuid>,
    ) -> Result<Vec<TabSummary>, &'static str> {
        // One host-only helper child per call. The total bound is the whole command,
        // not just a step, so a slow Mac is reported rather than truncated mid-flow.
        let total = if create.is_some() {
            TAB_CREATE_TOTAL
        } else {
            TAB_LIST_TOTAL
        };
        tokio::time::timeout(total, self.read_tab_directory(create))
            .await
            .unwrap_or(Err("helper_call_timed_out"))
    }

    async fn read_tab_directory(
        &self,
        create: Option<Uuid>,
    ) -> Result<Vec<TabSummary>, &'static str> {
        // `list_tabs` must be discovered; `create_mobile_tab` is host-only and is
        // reachable by direct call without ever entering the model's catalog.
        let tools = ScopedStdioTools::connect_direct(
            MCP_SERVER,
            &self.helper,
            &self.home,
            &self.environment,
            &[LIST_TABS],
            &[CREATE_MOBILE_TAB],
        )
        .await
        .map_err(ScopedHelperError::code)?;
        if !tools.supports_terminal_tabs() {
            return Err("terminal_tabs_unsupported");
        }
        if let Some(tab) = create {
            tools
                .call(CREATE_MOBILE_TAB, json!({"tab":tab}))
                .await
                .map_err(ScopedHelperError::code)?;
        }
        confirm_tab_directory(&tools, create).await
    }

    pub(super) async fn respond(
        &self,
        record: &Conversation,
        bound_tab_id: Option<Uuid>,
        can_control_terminal: bool,
        lease: &mut Lease,
        on_progress: Option<ProgressSink>,
    ) -> Result<TurnOutcome, &'static str> {
        tokio::time::timeout(
            TURN_TIMEOUT,
            self.run(
                record,
                bound_tab_id,
                can_control_terminal,
                lease,
                on_progress,
            ),
        )
        .await
        .map_err(|_| "turn_timed_out")?
    }

    async fn run(
        &self,
        record: &Conversation,
        bound_tab_id: Option<Uuid>,
        can_control_terminal: bool,
        lease: &Lease,
        on_progress: Option<ProgressSink>,
    ) -> Result<TurnOutcome, &'static str> {
        let emit_progress = |text: &str| {
            if let Some(sink) = &on_progress {
                sink(text.to_owned());
            }
        };
        emit_progress("正在读取终端实时状态…");
        // Each turn owns its helper child. Dropping the turn on revoke or shutdown drops that child as well.
        let tools = self.tools().await.map_err(ScopedHelperError::code)?;
        let helper_supports_control = tools.supports_terminal_control();
        let write_allowed = can_control_terminal && helper_supports_control;
        let definitions: Vec<_> = tools
            .definitions()
            .into_iter()
            .filter(|def| permitted_for_turn(&def.name, write_allowed, helper_supports_control))
            .collect();
        let mut used_bytes = 0;
        let tail = record
            .messages
            .iter()
            .rev()
            .take_while(|entry| {
                used_bytes += entry.text.len();
                used_bytes <= HISTORY_BUDGET_BYTES
            })
            .count();
        let system_prompt = if bound_tab_id.is_some() && helper_supports_control {
            BRAIN_SYSTEM
        } else {
            LEGACY_SYSTEM
        };
        let mut messages = vec![Message::system(system_prompt)];
        if let Some(tab_id) = bound_tab_id {
            let grounding = build_bound_tab_context(&tools, record, tab_id, write_allowed).await;
            messages.push(Message::system(grounding));
        } else {
            if let Some(live_tabs) = fetch_all_tab_details(&tools).await {
                messages.push(Message::system(format_live_tabs_summary(&live_tabs, None)));
            }
            if let Some(summary) = record.context_summary.as_deref()
                && !summary.trim().is_empty()
            {
                messages.push(Message::system(format!(
                    "<earlier_conversation_summary>\n{summary}\n</earlier_conversation_summary>"
                )));
            }
        }
        messages.extend(
            record
                .messages
                .iter()
                .skip(record.messages.len() - tail)
                .map(|entry| match entry.role {
                    Role::User => Message::user(entry.text.as_str()),
                    Role::Assistant => Message::assistant(entry.text.as_str(), Vec::new()),
                }),
        );
        let mut took_control = false;
        let mut outcome: Result<String, &'static str> = Err("model_round_limit");
        for _ in 0..MODEL_ROUNDS {
            if !lease.active() {
                outcome = Err("device_revoked");
                break;
            }
            let completion = match self.provider.complete(&messages, &definitions).await {
                Ok(completion) => completion,
                Err(_) => {
                    outcome = Err("provider_request_failed");
                    break;
                }
            };
            if completion.tool_calls.is_empty() {
                if completion.content.trim().is_empty() {
                    outcome = Err("provider_empty_reply");
                } else {
                    outcome = Ok(completion
                        .content
                        .chars()
                        .take(MAX_ANSWER_CHARS)
                        .collect::<String>());
                }
                break;
            }
            if completion.tool_calls.len() > TOOLS_PER_ROUND {
                outcome = Err("too_many_tool_calls");
                break;
            }
            if completion.is_incomplete() {
                outcome = Err("incomplete_tool_calls");
                break;
            }
            let content: String = completion
                .content
                .chars()
                .take(MAX_ANSWER_CHARS)
                .collect::<String>();
            messages.push(Message::assistant(content, completion.tool_calls.clone()));
            let mut fatal = None;
            for call in &completion.tool_calls {
                if !lease.active() {
                    fatal = Some("device_revoked");
                    break;
                }
                emit_progress(progress_label_for_tool(&call.name));
                match dispatch(
                    &tools,
                    call,
                    bound_tab_id,
                    write_allowed,
                    helper_supports_control,
                    &mut took_control,
                )
                .await
                {
                    Ok(output) => messages.push(Message::tool(call, output)),
                    Err(code) => {
                        fatal = Some(code);
                        break;
                    }
                }
            }
            if let Some(code) = fatal {
                outcome = Err(code);
                break;
            }
        }
        // Always release the Mac keyboard lease before returning from the turn.
        if took_control
            && let Some(tab_id) = bound_tab_id
            && tools.has_tool("release_tab")
        {
            let _ = tools.call("release_tab", json!({"tab": tab_id})).await;
        }
        let answer = outcome?;
        let tab_update = if let Some(tab_id) = bound_tab_id {
            fetch_tab_details(&tools, tab_id)
                .await
                .map(|details| TabContextUpdate {
                    title: (!details.title.trim().is_empty()).then_some(details.title),
                    directory: details.current_directory,
                    agent_kind: details.agent_kind,
                    agent_activity: details.agent_activity,
                })
        } else {
            None
        };
        Ok(TurnOutcome { answer, tab_update })
    }
}

pub(super) struct TabDirectoryPoller {
    helper: PathBuf,
    home: PathBuf,
    environment: BTreeMap<String, String>,
    tools: Option<ScopedStdioTools>,
}

impl TabDirectoryPoller {
    pub(super) async fn poll(&mut self) -> Result<Vec<TabSummary>, &'static str> {
        tokio::time::timeout(TAB_LIST_TOTAL, self.poll_inner())
            .await
            .unwrap_or_else(|_| {
                self.tools = None;
                Err("helper_call_timed_out")
            })
    }

    async fn poll_inner(&mut self) -> Result<Vec<TabSummary>, &'static str> {
        if self.tools.is_none() {
            let tools = ScopedStdioTools::connect_direct(
                MCP_SERVER,
                &self.helper,
                &self.home,
                &self.environment,
                &[LIST_TABS],
                &[],
            )
            .await
            .map_err(ScopedHelperError::code)?;
            if !tools.supports_terminal_tabs() {
                return Err("terminal_tabs_unsupported");
            }
            self.tools = Some(tools);
        }
        let result = match self
            .tools
            .as_ref()
            .unwrap()
            .call(LIST_TABS, json!({}))
            .await
        {
            Ok(result) => result,
            Err(error) => {
                self.tools = None;
                return Err(error.code());
            }
        };
        parse_tab_directory(result)
    }
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::lan_chat) struct TabSummary {
    pub(super) id: Uuid,
    pub(super) title: String,
    pub(super) state: String,
    pub(super) is_selected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) agent_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) agent_activity: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct TabDetails {
    id: Uuid,
    #[serde(default)]
    title: String,
    #[serde(default)]
    subtitle: Option<String>,
    #[serde(default)]
    current_directory: Option<String>,
    #[serde(default)]
    shell_name: Option<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    ai_controlled: Option<bool>,
    #[serde(default)]
    ai_last_lease_release_reason: Option<String>,
    #[serde(default)]
    agent_kind: Option<String>,
    #[serde(default)]
    agent_activity: Option<String>,
    #[serde(default)]
    agent_block_reason: Option<String>,
}

async fn confirm_tab_directory(
    tools: &ScopedStdioTools,
    created: Option<Uuid>,
) -> Result<Vec<TabSummary>, &'static str> {
    const CONFIRM_TOTAL: Duration = Duration::from_secs(20);
    const CONFIRM_INTERVAL: Duration = Duration::from_millis(200);
    let read = async {
        loop {
            let result = tools
                .call(LIST_TABS, json!({}))
                .await
                .map_err(ScopedHelperError::code)?;
            let tabs = parse_tab_directory(result)?;
            if created.is_none_or(|id| tabs.iter().any(|tab| tab.id == id)) {
                return Ok(tabs);
            }
            // Mac publishes its state asynchronously after acknowledging creation.
            // Only re-read the directory; never retry the create side effect.
            tokio::time::sleep(CONFIRM_INTERVAL).await;
        }
    };
    if created.is_some() {
        tokio::time::timeout(CONFIRM_TOTAL, read)
            .await
            .unwrap_or(Err("terminal_create_outcome_unknown"))
    } else {
        read.await
    }
}

pub(super) fn sanitize_tab_summaries(tabs: &mut [TabSummary]) -> Result<(), &'static str> {
    let invalid = "invalid_terminal_tab_directory";
    let mut ids = std::collections::BTreeSet::new();
    for tab in tabs {
        if tab.id.is_nil() || !ids.insert(tab.id) {
            return Err(invalid);
        }
        // Clear a title the phone must not render: it is a path, too long to
        // display, or carries control characters. Redact the rest, keeping it
        // free of separators so the client can never read a path out of it.
        if tab.title.chars().count() > MAX_TAB_TITLE_CHARS
            || tab.title.chars().any(|ch| ch.is_control())
        {
            tab.title.clear();
        } else {
            tab.title = willdeep_core::judge::redact_credentials(&tab.title)
                .chars()
                .filter(|ch| !matches!(ch, '/' | '\\'))
                .take(MAX_TAB_TITLE_CHARS)
                .collect();
        }
        if !matches!(tab.state.as_str(), "running" | "exited" | "unknown") {
            tab.state = if tab
                .state
                .strip_prefix("exited(")
                .and_then(|s| s.strip_suffix(')'))
                .is_some_and(|code| code.parse::<i32>().is_ok())
            {
                "exited".into()
            } else {
                "unknown".into()
            };
        }
        tab.agent_kind = tab
            .agent_kind
            .take()
            .filter(|kind| matches!(kind.as_str(), "claude" | "codex" | "willdeep" | "agy"));
        tab.agent_activity = tab.agent_activity.take().filter(|activity| {
            matches!(
                activity.as_str(),
                "working" | "idle" | "blocked" | "exited" | "unknown"
            )
        });
    }
    Ok(())
}

fn parse_tab_directory(result: Value) -> Result<Vec<TabSummary>, &'static str> {
    let invalid = "invalid_terminal_tab_directory";
    // MuseTerm's stdio helper encodes the directory as one MCP text item.
    let content = result["content"].as_array().ok_or(invalid)?;
    let [item] = content.as_slice() else {
        return Err(invalid);
    };
    let text = item["text"]
        .as_str()
        .filter(|_| item["type"] == "text")
        .ok_or(invalid)?;
    let mut tabs: Vec<TabSummary> = serde_json::from_str(text).map_err(|_| invalid)?;
    sanitize_tab_summaries(&mut tabs)?;
    Ok(tabs)
}

fn extract_mcp_text(result: &Value) -> Option<&str> {
    let content = result.get("content")?.as_array()?;
    let [item] = content.as_slice() else {
        return None;
    };
    item.get("text")
        .and_then(Value::as_str)
        .filter(|_| item.get("type").and_then(Value::as_str) == Some("text"))
}

async fn fetch_all_tab_details(tools: &ScopedStdioTools) -> Option<Vec<TabDetails>> {
    let result = tools.call(LIST_TABS, json!({})).await.ok()?;
    let text = extract_mcp_text(&result)?;
    serde_json::from_str(text).ok()
}

async fn fetch_tab_details(tools: &ScopedStdioTools, tab_id: Uuid) -> Option<TabDetails> {
    fetch_all_tab_details(tools)
        .await?
        .into_iter()
        .find(|tab| tab.id == tab_id)
}

fn format_live_tabs_summary(tabs: &[TabDetails], bound_tab_id: Option<Uuid>) -> String {
    let mut out = String::from("<live_museterm_tabs>\n");
    out.push_str(&format!("live_tab_count: {}\n", tabs.len()));
    for (idx, tab) in tabs.iter().enumerate() {
        let title = if tab.title.trim().is_empty() {
            "(untitled)"
        } else {
            tab.title.as_str()
        };
        let mut line = format!("{}. {} [state={}", idx + 1, title, tab.state);
        if let Some(kind) = tab.agent_kind.as_deref() {
            line.push_str(&format!(
                ", agent={}:{}",
                kind,
                tab.agent_activity.as_deref().unwrap_or("unknown")
            ));
        }
        if bound_tab_id == Some(tab.id) {
            line.push_str(", current_bound_tab");
        }
        line.push_str("]\n");
        out.push_str(&line);
    }
    out.push_str("</live_museterm_tabs>");
    out
}

async fn build_bound_tab_context(
    tools: &ScopedStdioTools,
    record: &Conversation,
    tab_id: Uuid,
    can_control_terminal: bool,
) -> String {
    let all_tabs = fetch_all_tab_details(tools).await;
    let details = all_tabs
        .as_ref()
        .and_then(|tabs| tabs.iter().find(|tab| tab.id == tab_id));
    let screen = if tools.has_tool("read_screen") {
        tools
            .call("read_screen", json!({"tab": tab_id, "chars": 3500}))
            .await
            .ok()
            .and_then(|v| extract_mcp_text(&v).map(str::to_owned))
            .map(|text| willdeep_core::judge::redact_credentials_preserving_layout(&text))
    } else {
        None
    };
    let commands = if tools.has_tool("read_commands") {
        tools
            .call("read_commands", json!({"tab": tab_id, "chars": 300}))
            .await
            .ok()
            .and_then(|v| extract_mcp_text(&v).map(str::to_owned))
            .map(|text| {
                willdeep_core::judge::redact_credentials_preserving_layout(&text)
                    .chars()
                    .take(1800)
                    .collect::<String>()
            })
    } else {
        None
    };

    let mut out = String::from("<bound_tab_context>\n");
    out.push_str(&format!("bound_tab_id: {tab_id}\n"));
    out.push_str(&format!("can_control_terminal: {can_control_terminal}\n"));
    if let Some(details) = details {
        out.push_str(&format!("title: {}\n", details.title));
        if let Some(subtitle) = details.subtitle.as_deref().filter(|s| !s.is_empty()) {
            out.push_str(&format!("subtitle: {subtitle}\n"));
        }
        if let Some(dir) = details
            .current_directory
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            out.push_str(&format!("current_directory: {dir}\n"));
        }
        if let Some(shell) = details.shell_name.as_deref().filter(|s| !s.is_empty()) {
            out.push_str(&format!("shell: {shell}\n"));
        }
        out.push_str(&format!("state: {}\n", details.state));
        if let Some(kind) = details.agent_kind.as_deref() {
            out.push_str(&format!(
                "agent: {} ({})\n",
                kind,
                details.agent_activity.as_deref().unwrap_or("unknown")
            ));
        }
        if let Some(reason) = details.agent_block_reason.as_deref() {
            out.push_str(&format!("agent_block_reason: {reason}\n"));
        }
        if let Some(controlled) = details.ai_controlled {
            out.push_str(&format!("ai_controlled: {controlled}\n"));
        }
        if let Some(release) = details.ai_last_lease_release_reason.as_deref() {
            out.push_str(&format!("last_lease_release_reason: {release}\n"));
        }
    } else {
        out.push_str("live_tab_status: unavailable_or_closed\n");
        if let Some(dir) = record.last_directory.as_deref() {
            out.push_str(&format!("last_known_directory: {dir}\n"));
        }
        if let Some(kind) = record.last_agent_kind.as_deref() {
            out.push_str(&format!("last_known_agent: {kind}\n"));
        }
    }
    if let Some(summary) = record
        .context_summary
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        out.push_str("\n[Earlier conversation memory]\n");
        out.push_str(summary);
        out.push('\n');
    }
    if let Some(screen) = screen.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str("\n[Live visible terminal screen (redacted)]\n");
        out.push_str(screen);
        out.push('\n');
    }
    if let Some(commands) = commands.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str("\n[Recent structured commands (redacted)]\n");
        out.push_str(commands);
        out.push('\n');
    }
    out.push_str("</bound_tab_context>");
    if let Some(tabs) = all_tabs.as_deref() {
        out.push('\n');
        out.push_str(&format_live_tabs_summary(tabs, Some(tab_id)));
    }
    out
}

async fn dispatch(
    tools: &ScopedStdioTools,
    call: &ToolCall,
    bound_tab_id: Option<Uuid>,
    write_allowed: bool,
    helper_supports_control: bool,
    took_control: &mut bool,
) -> Result<String, &'static str> {
    // The model never reaches ToolRegistry or generic MCP dispatch. Check the exact
    // literal names again before calling into the scoped client's own allowlist.
    if !permitted_for_turn(&call.name, write_allowed, helper_supports_control) {
        return Ok("helper_tool_denied".into());
    }
    let Ok(mut arguments) = call.parsed_arguments() else {
        return Ok("helper_invalid_contract".into());
    };
    if let Some(expected_tab) = bound_tab_id
        && TAB_SCOPED_TOOLS.contains(&call.name.as_str())
    {
        let Some(obj) = arguments.as_object_mut() else {
            return Ok("helper_invalid_contract".into());
        };
        if let Some(raw_tab) = obj.get("tab") {
            let Some(parsed) = raw_tab.as_str().and_then(|s| Uuid::parse_str(s).ok()) else {
                return Ok("tab_scope_mismatch".into());
            };
            if parsed != expected_tab {
                return Ok("tab_scope_mismatch".into());
            }
        } else {
            obj.insert("tab".into(), json!(expected_tab.to_string()));
        }
    }
    match tools.call(&call.name, arguments).await {
        Ok(result) => {
            if matches!(call.name.as_str(), "takeover_tab" | "resume_tab_control") {
                *took_control = true;
            } else if call.name == "release_tab" {
                *took_control = false;
            }
            Ok(
                willdeep_core::judge::redact_credentials_preserving_layout(&result.to_string())
                    .chars()
                    .take(MAX_TOOL_OUTPUT_CHARS)
                    .collect(),
            )
        }
        Err(error @ (ScopedHelperError::CallTimedOut | ScopedHelperError::Disconnected)) => {
            Err(error.code())
        }
        Err(error) => Ok(error.code().into()),
    }
}

fn permitted_for_turn(name: &str, write_allowed: bool, helper_supports_control: bool) -> bool {
    if name == LIST_TABS || name == "get_agent_state" || OPTIONAL_READ_TOOLS.contains(&name) {
        return true;
    }
    if name == "bind_agent" {
        return write_allowed || !helper_supports_control;
    }
    if OPTIONAL_WRITE_TOOLS.contains(&name) {
        return write_allowed;
    }
    false
}

#[cfg(test)]
fn permitted(name: &str) -> bool {
    PERMITTED.contains(&name)
}

fn helper_environment() -> BTreeMap<String, String> {
    // Do not forward model credentials, loader variables, shell initialization or WillDeep paths.
    ["HOME", "USER", "TMPDIR"]
        .into_iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| (name.to_owned(), value))
        })
        .collect()
}

fn load_provider(path: &Path) -> Result<Arc<dyn Provider>> {
    // Only the explicitly selected or sole [providers.*] table is decoded. Do not
    // use LoadedConfig: it can migrate MCP definitions and read/write normal state.
    let raw = fs::read_to_string(path).map_err(|_| {
        anyhow::anyhow!("mobile control needs a configured WillDeep model provider")
    })?;
    let raw: toml::Value = toml::from_str(&raw)
        .map_err(|_| anyhow::anyhow!("invalid model provider source configuration"))?;
    let providers = raw
        .get("providers")
        .and_then(toml::Value::as_table)
        .context("mobile control requires an explicit provider profile")?;
    let chosen = match raw.get("default_provider") {
        Some(name) => name.as_str().and_then(|name| providers.get(name)),
        None if providers.len() == 1 => providers.values().next(),
        None => None,
    }
    .context("choose one default WillDeep model provider for mobile control")?;
    let profile: crate::config::ProviderProfile = chosen
        .clone()
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid selected mobile control provider profile"))?;
    let variables = [profile.api_base_env.as_ref(), profile.api_key_env.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|name| {
            std::env::var(name.as_str())
                .ok()
                .map(|value| (name.clone(), value))
        })
        .collect();
    let mut config = crate::provider_settings::ProviderEnvironment::from_values(variables)
        .resolve(Some(&profile), None)
        .map_err(|_| {
            anyhow::anyhow!("selected mobile control provider has invalid or missing settings")
        })?;
    let endpoint = reqwest::Url::parse(&config.base_url)
        .map_err(|_| anyhow::anyhow!("invalid mobile control provider endpoint"))?;
    let loopback = endpoint.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    ensure!(
        endpoint.scheme() == "https" || loopback,
        "mobile control provider requires HTTPS or a local loopback endpoint"
    );
    config.allow_request_replay = false;
    build_provider(config)
        .map_err(|_| anyhow::anyhow!("cannot prepare selected mobile control provider"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn create_confirmation_reads_delayed_publication_without_repeating_creation() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("willdeep-tab-confirm-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let helper = root.join("helper.sh");
        let tab = Uuid::new_v4();
        let script = format!(
            r#"#!/bin/sh
n=0
reads=0
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      n=$((n+1))
      printf '{{"id":%s,"result":{{"capabilities":{{"experimental":{{"museterm_terminal_tabs":true}}}}}}}}\n' "$n" ;;
    *'"method":"tools/list"'*)
      n=$((n+1))
      printf '{{"id":%s,"result":{{"tools":[{{"name":"list_tabs","inputSchema":{{"type":"object"}}}}]}}}}\n' "$n" ;;
    *'"name":"create_mobile_tab"'*)
      n=$((n+1))
      printf x >> created-count
      printf '{{"id":%s,"result":{{"content":[],"isError":false}}}}\n' "$n" ;;
    *'"method":"tools/call"'*)
      n=$((n+1))
      reads=$((reads+1))
      if [ "$reads" -lt 3 ]; then
        printf '{{"id":%s,"result":{{"content":[{{"type":"text","text":"[]"}}]}}}}\n' "$n"
      else
        printf '{{"id":%s,"result":{{"content":[{{"type":"text","text":"%s"}}]}}}}\n' "$n" '[{{\"id\":\"{tab}\",\"title\":\"shell\",\"state\":\"running\",\"isSelected\":false}}]'
      fi ;;
  esac
done
"#
        );
        std::fs::write(&helper, script).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let tools = ScopedStdioTools::connect_direct(
            MCP_SERVER,
            &helper,
            &root,
            &BTreeMap::new(),
            &[LIST_TABS],
            TAB_CREATE_DIRECT,
        )
        .await
        .unwrap();
        tools
            .call(CREATE_MOBILE_TAB, json!({"tab":tab}))
            .await
            .unwrap();
        let tabs = confirm_tab_directory(&tools, Some(tab)).await.unwrap();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, tab);
        assert_eq!(
            std::fs::read_to_string(root.join("created-count")).unwrap(),
            "x"
        );
        drop(tools);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_tab_lane_never_offers_terminal_creation_to_the_model() {
        assert!(!PERMITTED.contains(&CREATE_MOBILE_TAB));
        assert!(TAB_CREATE_DIRECT.contains(&CREATE_MOBILE_TAB));
        for forged in [
            "create_mobile_tab ",
            "CreateMobileTab",
            "mcp__museterm__create_mobile_tab",
            "create_terminal_tab",
        ] {
            assert!(!permitted(forged), "{forged} must not be dispatchable");
        }
    }

    #[test]
    fn a_malformed_directory_is_refused_rather_than_rendered_partially() {
        let text = |value: &str| json!({"content":[{"type":"text","text":value}]});
        for bad in [
            json!({}),
            json!({"content":[]}),
            json!({"content":[{"type":"image","data":"x"}]}),
            json!({"content":[{"type":"text","text":"not json"}]}),
            text("[{\"id\":\"not-a-uuid\"}]"),
            text(&format!(
                "[{}]",
                ["00000000-0000-0000-0000-000000000000"; 2].join(",")
            )),
        ] {
            let rendered = bad.to_string();
            assert!(
                parse_tab_directory(bad).is_err(),
                "{rendered} must be refused"
            );
        }
    }

    #[test]
    fn the_directory_normalizes_states_and_drops_unknown_agent_fields() {
        let first = "11111111-2222-3333-4444-555555555555";
        let second = "66666666-7777-8888-9999-aaaaaaaaaaaa";
        let directory = json!({"content":[{"type":"text","text":format!(
            "[{{\"id\":\"{first}\",\"title\":\"shell in ~/src\",\"state\":\"exited(0)\",\
             \"isSelected\":true,\"agentKind\":\"nope\",\"agentActivity\":\"busy\"}},\
             {{\"id\":\"{second}\",\"title\":\"agent\",\"state\":\"running\",\"isSelected\":false,\
             \"agentKind\":\"claude\",\"agentActivity\":\"working\"}}]"
        )}]});
        let tabs = parse_tab_directory(directory).expect("a well-formed directory is accepted");
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].state, "exited", "exit codes are not relayed");
        assert_eq!(tabs[1].state, "running");
        assert!(
            tabs[0].agent_kind.is_none(),
            "an unknown agent kind must not be relayed"
        );
        assert!(
            tabs[0].agent_activity.is_none(),
            "an unknown activity must not be relayed"
        );
        assert_eq!(tabs[1].agent_kind.as_deref(), Some("claude"));
        assert_eq!(tabs[1].agent_activity.as_deref(), Some("working"));
    }

    #[test]
    fn a_credential_bearing_title_is_redacted_before_reaching_the_phone() {
        let id = "11111111-2222-3333-4444-555555555555";
        let directory = json!({"content":[{"type":"text","text":format!(
            "[{{\"id\":\"{id}\",\"title\":\"export OPENAI_API_KEY=PLAIN_TEXT in ~/src\",\
             \"state\":\"running\",\"isSelected\":false}}]"
        )}]});
        let tabs = parse_tab_directory(directory).expect("a credential-bearing title still lists");
        assert_eq!(tabs.len(), 1);
        assert!(
            !tabs[0].title.contains("PLAIN_TEXT"),
            "a key-shaped title must not be relayed verbatim, got {:?}",
            tabs[0].title
        );
    }

    #[test]
    fn shell_file_plugin_and_extra_mcp_names_never_pass_the_dispatch_gate() {
        assert_eq!(
            PERMITTED,
            ["list_tabs", "get_agent_state", "bind_agent"].as_slice()
        );
        for forged in [
            "run_command",
            "create_file",
            "edit_file",
            "shell",
            "bash",
            "exec",
            "mcp__github__get_issue",
            "mcp__museterm__list_tabs",
            "list_mcp_tools",
            "call_mcp_tool",
            "spawn_agent",
            "terminal.exec",
            "bind_agent ",
        ] {
            assert!(!permitted(forged), "{forged} must not be dispatchable");
        }
        for allowed in PERMITTED {
            assert!(permitted(allowed));
        }
    }

    #[test]
    fn agy_agent_kind_is_accepted_and_control_tools_require_write_permission() {
        let id = "11111111-2222-3333-4444-555555555555";
        let directory = json!({"content":[{"type":"text","text":format!(
            "[{{\"id\":\"{id}\",\"title\":\"museterm\",\"state\":\"running\",\"isSelected\":true,\
              \"agentKind\":\"agy\",\"agentActivity\":\"working\"}}]"
        )}]});
        let tabs = parse_tab_directory(directory).unwrap();
        assert_eq!(tabs[0].agent_kind.as_deref(), Some("agy"));
        assert_eq!(tabs[0].agent_activity.as_deref(), Some("working"));

        // Read tools are always allowed; write tools require write_allowed == true.
        for read in [
            "list_tabs",
            "read_screen",
            "read_history",
            "read_commands",
            "wait_tab",
            "get_agent_state",
        ] {
            assert!(
                permitted_for_turn(read, false, true),
                "{read} should be readable"
            );
            assert!(
                permitted_for_turn(read, true, true),
                "{read} should be readable"
            );
        }
        for write in [
            "takeover_tab",
            "renew_tab_control",
            "resume_tab_control",
            "release_tab",
            "send_text",
            "send_key",
        ] {
            assert!(
                !permitted_for_turn(write, false, true),
                "{write} must be blocked without grant"
            );
            assert!(
                permitted_for_turn(write, true, true),
                "{write} should be allowed with grant"
            );
        }
        assert!(!permitted_for_turn("create_mobile_tab", true, true));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dispatch_pins_calls_to_bound_tab_and_tracks_control_lease() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("willdeep-pin-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let helper = root.join("helper.sh");
        let script = r#"#!/bin/sh
n=0
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      n=$((n+1))
      printf '{"id":%s,"result":{"capabilities":{"experimental":{"museterm_terminal_tabs":true,"museterm_terminal_control":true}}}}\n' "$n" ;;
    *'"method":"tools/list"'*)
      n=$((n+1))
      printf '{"id":%s,"result":{"tools":[{"name":"list_tabs","inputSchema":{"type":"object"}},{"name":"get_agent_state","inputSchema":{"type":"object"}},{"name":"bind_agent","inputSchema":{"type":"object"}},{"name":"takeover_tab","inputSchema":{"type":"object"}},{"name":"release_tab","inputSchema":{"type":"object"}},{"name":"send_text","inputSchema":{"type":"object"}}]}}\n' "$n" ;;
    *'"method":"tools/call"'*)
      n=$((n+1))
      printf '{"id":%s,"result":{"content":[{"type":"text","text":"ok"}],"isError":false}}\n' "$n" ;;
  esac
done
"#;
        std::fs::write(&helper, script).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let tools = ScopedStdioTools::connect_with_optional(
            MCP_SERVER,
            &helper,
            &root,
            &BTreeMap::new(),
            PERMITTED,
            ALL_OPTIONAL_TOOLS,
            &[],
        )
        .await
        .unwrap();
        let bound = Uuid::new_v4();
        let other = Uuid::new_v4();
        let mut took = false;

        let wrong_tab_call = ToolCall {
            id: "c1".into(),
            name: "send_text".into(),
            arguments: json!({"tab": other, "text": "pwd\r"}).to_string(),
        };
        let denied = dispatch(&tools, &wrong_tab_call, Some(bound), true, true, &mut took)
            .await
            .unwrap();
        assert_eq!(denied, "tab_scope_mismatch");
        assert!(!took);

        let takeover_call = ToolCall {
            id: "c2".into(),
            name: "takeover_tab".into(),
            arguments: json!({}).to_string(),
        };
        let ok = dispatch(&tools, &takeover_call, Some(bound), true, true, &mut took)
            .await
            .unwrap();
        assert!(ok.contains("ok"));
        assert!(took);

        let release_call = ToolCall {
            id: "c3".into(),
            name: "release_tab".into(),
            arguments: json!({"tab": bound}).to_string(),
        };
        let ok = dispatch(&tools, &release_call, Some(bound), true, true, &mut took)
            .await
            .unwrap();
        assert!(ok.contains("ok"));
        assert!(!took);

        drop(tools);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn live_tabs_summary_reports_exact_fresh_count_and_bound_marker() {
        let bound = Uuid::new_v4();
        let tab = TabDetails {
            id: bound,
            title: "museterm".into(),
            subtitle: None,
            current_directory: None,
            shell_name: Some("zsh".into()),
            state: "running".into(),
            ai_controlled: None,
            ai_last_lease_release_reason: None,
            agent_kind: Some("agy".into()),
            agent_activity: Some("working".into()),
            agent_block_reason: None,
        };
        let summary = format_live_tabs_summary(&[tab], Some(bound));
        assert!(summary.contains("live_tab_count: 1"));
        assert!(
            summary.contains("1. museterm [state=running, agent=agy:working, current_bound_tab]")
        );
    }
}
