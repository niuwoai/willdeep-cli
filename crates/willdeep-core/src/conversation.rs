//! Human-facing projection. Never mutate model history or use display progress
//! as evidence that a task has actually completed.
use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::types::{Message, MessageSource, Role};

/// `ask_user` 工具调用在输出流与会话回放里的状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskUserStatus {
    Pending,
    Answered,
    Skipped,
    Failed,
}

/// `ask_user` 工具调用的人类可读投影（问题、可选项、状态与脱敏后的回答）。
/// 原始工具参数与输出不出公共投影；这里的文本均经过凭据打码。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskUserTrace {
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multi_select: bool,
    pub status: AskUserStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
}

/// Only classify a result paired with this call. An unmatched or interrupted
/// operation needs attention even if another turn reused the call ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolReceipt {
    Unconfirmed,
    Failed,
    Returned,
}

impl ToolReceipt {
    pub fn classify(call: &crate::types::ToolCall, result: &Message) -> Self {
        if result.role != Role::Tool
            || result.tool_call_id.as_deref() != Some(call.id.as_str())
            || crate::agent::has_unknown_effect(std::slice::from_ref(result))
        {
            Self::Unconfirmed
        } else if result.content.trim_start().starts_with("tool error:")
            || crate::agent::command_failed(call, &result.content)
        {
            Self::Failed
        } else {
            Self::Returned
        }
    }
}

/// 一次工具调用在回放里的样子：名字、脱敏摘要、有没有结果。原始参数不出投影——
/// Web 端的会话详情是公共投影，路径与凭据不能跟着走。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolTrace {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// 历史里有没有这条调用的结果；没有说明轮次在这里被打断了。
    pub completed: bool,
    /// 本地终端使用同一次调用的结果判断状态，公共字段 completed 仍只说明有回执。
    #[serde(skip)]
    pub receipt: ToolReceipt,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_proposal_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_user: Option<AskUserTrace>,
}

/// 从 `ask_user` 参数构造待回答投影；问题文本保留完整语义（仅做凭据打码），不再截成 96 字。
pub fn ask_user_request(arguments: &str) -> Option<AskUserTrace> {
    let parsed = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    let question = parsed.get("question")?.as_str()?.trim();
    if question.is_empty() {
        return None;
    }
    let question = crate::judge::redact_credentials(question);
    if question.trim().is_empty() {
        return None;
    }
    let options = parsed
        .get("options")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(crate::judge::redact_credentials)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let multi_select = parsed
        .get("multi_select")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Some(AskUserTrace {
        question,
        options,
        multi_select,
        status: AskUserStatus::Pending,
        answer: None,
    })
}

/// 结合 `ask_user` 的参数与工具输出构造终态投影（已回答 / 已跳过 / 失败）。
pub fn ask_user_completion(arguments: &str, output: &str, is_error: bool) -> Option<AskUserTrace> {
    let mut trace = ask_user_request(arguments)?;
    let trimmed = output.trim();
    let failed = is_error || trimmed.starts_with("tool error:");
    if failed {
        trace.status = if trimmed.contains("user skipped ask_user") {
            AskUserStatus::Skipped
        } else {
            AskUserStatus::Failed
        };
        trace.answer = None;
        return Some(trace);
    }
    let decoded = decode_user_answer(trimmed).unwrap_or_else(|| trimmed.to_owned());
    let redacted = crate::judge::redact_credentials(&decoded);
    trace.status = AskUserStatus::Answered;
    trace.answer = Some(redacted);
    Some(trace)
}

fn decode_user_answer(raw: &str) -> Option<String> {
    let inner = raw
        .strip_prefix("<user_answer>")?
        .strip_suffix("</user_answer>")?;
    Some(
        inner
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
}

/// Project only the identity of a native child proposal, never its tool output.
pub fn child_proposal_id(output: &str) -> Option<uuid::Uuid> {
    let receipt: serde_json::Value = serde_json::from_str(output).ok()?;
    if receipt["status"] != "awaiting_user_start" {
        return None;
    }
    receipt["proposal_id"].as_str()?.parse().ok()
}

/// 工具调用的一句话摘要：够回答「准备做什么」，又不把路径和凭据带出去。
///
/// - 命令优先展示非空 `label`；旧调用回退到命令，保留词序；
/// - 清除终端与双向控制，折叠空白，看起来像路径的词换成 `…`，包括
///   `/abs`、`~/x` 与 `--flag=/abs`；按命令审批同一套规则打码，再按**字符**截断。
/// - `label` 只是展示文案，不能证明命令已完成，也不参与执行或审批判定。
///
/// 认不出的工具返回 `None`：宁可不显示，也不要把一段不知道含什么的参数漏出去。
pub fn tool_detail(name: &str, arguments: &str) -> Option<String> {
    const MAX_DETAIL_CHARS: usize = 96;
    let parsed = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    let detail = match name {
        "run_command" => {
            let command = parsed.get("command")?.as_str()?;
            match parsed
                .get("label")
                .and_then(|value| value.as_str())
                .map(single_line_command_summary)
                .filter(|label| !label.trim().is_empty())
            {
                Some(label) => elide_label_paths(&label),
                None => single_line_command_summary(command)
                    .split_whitespace()
                    .map(elide_path_like)
                    .collect::<Vec<_>>()
                    .join(" "),
            }
        }
        "spawn_agent" => {
            let profile = parsed
                .get("profile")
                .and_then(|value| value.as_str())
                .unwrap_or("generalist");
            match parsed.get("label").and_then(|value| value.as_str()) {
                Some(label) if !label.trim().is_empty() => {
                    format!("{profile} · {}", label.trim())
                }
                _ => profile.to_owned(),
            }
        }
        "ask_user" => {
            // 问题本身就是给用户看的；记进工具行，对话框失效后还找得回来。
            let question = parsed.get("question")?.as_str()?.trim();
            if question.is_empty() {
                return None;
            }
            question.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        _ => return None,
    };
    let redacted = crate::judge::redact_credentials(&detail);
    if redacted.trim().is_empty() {
        return None;
    }
    let mut chars = redacted.chars();
    let excerpt: String = chars.by_ref().take(MAX_DETAIL_CHARS).collect();
    Some(if chars.next().is_some() {
        format!("{excerpt}…")
    } else {
        excerpt
    })
}

/// 工具行点开后展示的完整内容。
///
/// 与 [`tool_detail`] 同一套打码，但不省略路径、不截断：点开就是为了看清
/// 到底执行了什么。只认已经打过码的工具；认不出的返回 `None`，点开不显示
/// 一段来路不明的参数。
pub fn tool_expansion(name: &str, arguments: &str) -> Option<String> {
    let parsed = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    let full = match name {
        "run_command" => parsed.get("command")?.as_str()?.to_owned(),
        "spawn_agent" | "ask_user" => return tool_detail(name, arguments),
        _ => return None,
    };
    let redacted = crate::judge::redact_credentials(&full);
    let redacted = redacted.trim();
    (!redacted.is_empty()).then(|| redacted.to_owned())
}

/// Display-only: remove terminal sequences before redaction so embedded controls
/// cannot disguise a credential marker or inject extra tool rows. Unterminated
/// terminal strings are discarded through the end rather than shown as prose.
fn single_line_command_summary(text: &str) -> String {
    enum Sequence {
        Text,
        Escape,
        Csi,
        String,
        StringEscape,
    }
    let mut sequence = Sequence::Text;
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        sequence = match sequence {
            Sequence::Escape => match character {
                '[' => Sequence::Csi,
                ']' | 'P' | 'X' | '^' | '_' => Sequence::String,
                ' '..='/' => Sequence::Escape,
                _ => Sequence::Text,
            },
            Sequence::Csi => {
                if ('@'..='~').contains(&character) {
                    Sequence::Text
                } else {
                    Sequence::Csi
                }
            }
            Sequence::String | Sequence::StringEscape
                if matches!(character, '\u{7}' | '\u{9c}') =>
            {
                Sequence::Text
            }
            Sequence::StringEscape if character == '\\' => Sequence::Text,
            Sequence::String | Sequence::StringEscape => {
                if character == '\u{1b}' {
                    Sequence::StringEscape
                } else {
                    Sequence::String
                }
            }
            Sequence::Text => match character {
                '\u{1b}' => Sequence::Escape,
                '\u{9b}' => Sequence::Csi,
                '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => Sequence::String,
                value if value.is_whitespace() => {
                    output.push(' ');
                    Sequence::Text
                }
                value
                    if value.is_control()
                        || matches!(value, '\u{061c}' | '\u{200e}' | '\u{200f}'
                            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
                {
                    Sequence::Text
                }
                value => {
                    output.push(value);
                    Sequence::Text
                }
            },
        };
    }
    output
}

/// Label prose has no shell word boundaries: Chinese text and punctuation can
/// touch a path. Scan those boundaries without changing legacy command summaries.
/// Quoted paths are consumed together (including spaces); ordinary scheme URLs
/// remain readable, while file URLs still count as local paths.
fn elide_label_paths(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut offset = 0;
    while offset < text.len() {
        let rest = &text[offset..];
        let character = rest.chars().next().expect("offset is before the end");
        let closing_quote = match character {
            '\'' | '"' | '`' => Some(character),
            '‘' => Some('’'),
            '“' => Some('”'),
            _ => None,
        };
        if let Some(quote) = closing_quote {
            let quoted = &rest[character.len_utf8()..];
            if label_path_prefix_len(quoted).is_some() {
                let end = quoted.find(quote).map_or(rest.len(), |end| {
                    character.len_utf8() + end + quote.len_utf8()
                });
                output.push('…');
                offset += end;
                continue;
            }
        }
        let boundary = text[..offset].chars().next_back().is_none_or(|previous| {
            !previous.is_ascii_alphanumeric()
                && !matches!(previous, '_' | '-' | '.' | '/' | '\\' | '~')
        });
        if boundary {
            let scheme_end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '-' | '.'))
                .unwrap_or(rest.len());
            let is_url = character.is_ascii_alphabetic() && rest[scheme_end..].starts_with("://");
            let path_prefix = label_path_prefix_len(rest);
            if let Some(prefix_len) = path_prefix.or_else(|| is_url.then_some(scheme_end + 3)) {
                let mut url_closers = Vec::new();
                let end = rest[prefix_len..]
                    .find(|c| {
                        if is_url && path_prefix.is_none() {
                            match c {
                                '(' => url_closers.push(')'),
                                '[' => url_closers.push(']'),
                                ')' | ']' if url_closers.last() == Some(&c) => {
                                    let _ = url_closers.pop();
                                }
                                _ => return label_path_delimiter(c),
                            }
                            false
                        } else {
                            label_path_delimiter(c)
                        }
                    })
                    .map_or(rest.len(), |end| prefix_len + end);
                if path_prefix.is_some() {
                    output.push('…');
                } else {
                    output.push_str(&rest[..end]);
                }
                offset += end;
                continue;
            }
        }
        output.push(character);
        offset += character.len_utf8();
    }
    output.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn label_path_prefix_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if text
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    {
        Some(7)
    } else if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        Some(3)
    } else if ["~/", "~\\", "./", ".\\", "\\\\"]
        .iter()
        .any(|prefix| text.starts_with(*prefix))
    {
        Some(2)
    } else if ["../", "..\\"]
        .iter()
        .any(|prefix| text.starts_with(*prefix))
    {
        Some(3)
    } else if text.starts_with('/') {
        Some(1)
    } else {
        None
    }
}

fn label_path_delimiter(character: char) -> bool {
    character.is_whitespace()
        || matches!(
            character,
            '\'' | '"'
                | '`'
                | '‘'
                | '’'
                | '“'
                | '”'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | ','
                | ';'
                | '，'
                | '；'
                | '：'
                | '。'
                | '！'
                | '？'
                | '、'
        )
}

/// 看起来像路径的词换成省略号。
///
/// 判定放宽到 `--flag=/abs` 这种形式：把路径藏在等号后面是最常见的漏法。
/// 单引号和双引号也先剥掉再看，否则 `'/abs/x'` 会原样漏出去。
fn elide_path_like(token: &str) -> String {
    let candidate = token.split_once('=').map_or(token, |(_, value)| value);
    let candidate = candidate.trim_matches(|c| c == '\'' || c == '"');
    if candidate.starts_with('/') || candidate.starts_with('~') || candidate.starts_with("./") {
        return match token.split_once('=') {
            Some((flag, _)) => format!("{flag}=…"),
            None => "…".to_owned(),
        };
    }
    token.to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    InProgress,
    Done,
    Skipped,
    Failed,
    Blocked,
}

impl StepStatus {
    pub fn token(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub id: String,
    pub text: String,
    pub status: StepStatus,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Exact attempt whose terminal result completes this step, never a prose match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    #[serde(default)]
    pub summary: String,
    pub steps: Vec<PlanStep>,
}

impl Plan {
    /// Compare ordered step identities and titles, independently of progress.
    pub fn has_same_steps(&self, other: &Self) -> bool {
        self.steps.len() == other.steps.len()
            && self
                .steps
                .iter()
                .zip(&other.steps)
                .all(|(previous, next)| previous.id == next.id && previous.text == next.text)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ConversationItem {
    /// Index before filtering and card coalescing, for display-only turn boundaries.
    #[serde(skip)]
    pub message_index: Option<usize>,
    pub role: &'static str,
    pub content: String,
    pub attachment_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment_reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Plan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<crate::workflow::WorkflowRun>,
    pub details: Vec<String>,
    /// 这条 assistant 消息发起的工具调用，按发起顺序；回放时逐条落成工具行。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolTrace>,
    /// 产出这条消息的模型名。只有消息落盘时记下的才在这里，旧会话和派生
    /// 消息（摘要、归档引用）是空，空着就别显示，不要拿会话当前模型填。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<crate::types::MessageMetadata>,
}

/// Both surfaces use exactly this projection when reopening or refreshing a
/// session. Only explicitly sourced host instructions and federation notices become system items.
pub fn project(messages: &[Message], current_plan: Option<&Plan>) -> Vec<ConversationItem> {
    let mut items: Vec<ConversationItem> = Vec::new();
    let mut active: Option<usize> = None;
    let plan_calls: HashSet<&str> = messages
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .flat_map(|message| &message.tool_calls)
        .filter(|call| call.name == "update_plan")
        .map(|call| call.id.as_str())
        .collect();
    // 哪些工具调用在历史里有结果：没有的那些，轮次就是在那里被打断的。
    let answered: HashSet<&str> = messages
        .iter()
        .filter(|message| message.role == Role::Tool)
        .filter_map(|message| message.tool_call_id.as_deref())
        .collect();
    let workflow_calls: HashSet<&str> = messages
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .flat_map(|message| &message.tool_calls)
        .filter(|call| call.name == "workflow_control")
        .map(|call| call.id.as_str())
        .collect();
    for (message_index, message) in messages.iter().enumerate() {
        if message.role == Role::Tool
            && message
                .tool_call_id
                .as_deref()
                .is_some_and(|id| workflow_calls.contains(id))
            && let Some(workflow) = workflow_receipt(&message.content)
        {
            // Refresh one run in place; a retry has a new ID and keeps its own history.
            let index = items.iter().position(|entry| {
                entry
                    .workflow
                    .as_ref()
                    .is_some_and(|run| run.id == workflow.id)
            });
            let entry = if let Some(index) = index {
                &mut items[index]
            } else {
                items.push(item("workflow", String::new(), 0));
                items.last_mut().expect("workflow item was just pushed")
            };
            if entry
                .workflow
                .as_ref()
                .is_none_or(|previous| previous.revision <= workflow.revision)
            {
                entry.content = workflow.spec.name.clone();
                entry.workflow = Some(workflow);
            }
            continue;
        }
        if message.role == Role::Tool
            && message
                .tool_call_id
                .as_deref()
                .is_some_and(|id| plan_calls.contains(id))
            && let Some(receipt) = crate::planning::receipt(&message.content)
        {
            let index = active.unwrap_or_else(|| {
                items.push(item("plan", String::new(), 0));
                items.len() - 1
            });
            let same_plan = items[index]
                .plan
                .as_ref()
                .is_some_and(|previous| previous.has_same_steps(&receipt.plan));
            if receipt.replaced || !same_plan {
                items[index].details.clear();
            }
            items[index].plan = Some(receipt.plan);
            active = Some(index);
            continue;
        }
        let role = match message.role {
            Role::User
                if message.source == Some(MessageSource::HostInstruction)
                    && message.subagent_report_run_id().is_some() =>
            {
                continue;
            }
            Role::User if message.source == Some(MessageSource::HostInstruction) => "system",
            Role::System if message.source == Some(MessageSource::FederationNotice) => "system",
            Role::User => "user",
            // 只带工具调用、正文为空的 assistant 消息也要进投影：工具行回放靠它。
            Role::Assistant
                if !message.content.trim().is_empty() || !message.tool_calls.is_empty() =>
            {
                "assistant"
            }
            _ => continue,
        };
        // The goal engine's completion tag is protocol, not prose: history keeps
        // it, the projection drops it before anything renders or parses.
        let content = if role == "assistant" {
            visible_assistant_text(&message.content)
        } else {
            message.content.as_str()
        };
        if role == "assistant" {
            let existing = active.and_then(|index| items[index].plan.as_ref());
            if let Some((plan, is_new)) = parse_plan_reply(content, existing) {
                let index = active.unwrap_or_else(|| {
                    items.push(item("plan", String::new(), 0));
                    items.len() - 1
                });
                if is_new {
                    items[index].details.clear();
                }
                items[index].plan = Some(plan);
                if !items[index].details.iter().any(|detail| detail == content) {
                    items[index].details.push(content.to_owned());
                }
                active = Some(index);
                continue;
            }
        }
        let mut entry = item(role, content.to_owned(), message.attachments.len());
        entry.attachment_reference = attachment_reference(&message.attachments);
        entry.message_index = Some(message_index);
        entry.metadata = message.metadata;
        if role == "user" {
            entry.content = visible_user_text(&message.content).to_owned();
            // A context-only turn has no operator bubble to display.
            if entry.content.trim().is_empty() && entry.attachment_count == 0 {
                continue;
            }
        }
        if role == "system" && message.source != Some(MessageSource::FederationNotice) {
            entry.details.push(std::mem::take(&mut entry.content));
        }
        if role == "assistant" {
            // A reply that was nothing but the completion tag leaves no bubble;
            // tool-only messages still project their calls.
            if entry.content.trim().is_empty() && message.tool_calls.is_empty() {
                continue;
            }
            entry.model.clone_from(&message.model);
            entry.tools = message
                .tool_calls
                .iter()
                .map(|call| {
                    let matching_result = messages[message_index + 1..]
                        .iter()
                        .take_while(|result| {
                            result.role == Role::Tool
                                || crate::checkpoint::is_federation_notice(result)
                        })
                        .find(|result| {
                            result.role == Role::Tool
                                && result.tool_call_id.as_deref() == Some(call.id.as_str())
                        });
                    ToolTrace {
                        name: call.name.clone(),
                        detail: tool_detail(&call.name, &call.arguments),
                        completed: answered.contains(call.id.as_str()),
                        receipt: matching_result.map_or(ToolReceipt::Unconfirmed, |result| {
                            ToolReceipt::classify(call, result)
                        }),
                        child_proposal_id: if call.name == "start_session" {
                            matching_result.and_then(|result| child_proposal_id(&result.content))
                        } else {
                            None
                        },
                        ask_user: if call.name == "ask_user" {
                            match matching_result {
                                Some(result) => ask_user_completion(
                                    &call.arguments,
                                    &result.content,
                                    result.content.trim_start().starts_with("tool error:"),
                                ),
                                None => ask_user_request(&call.arguments),
                            }
                        } else {
                            None
                        },
                    }
                })
                .collect();
        }
        items.push(entry);
    }
    // Persisted host state wins over model self-reports and reuses the current
    // card. Keep details only when they still describe these steps.
    if let Some(plan) = current_plan.filter(|plan| !plan.steps.is_empty()) {
        let index = active.unwrap_or_else(|| {
            items.push(item("plan", String::new(), 0));
            items.len() - 1
        });
        let preserves_details = items[index].plan.as_ref().is_some_and(|previous| {
            previous.has_same_steps(plan)
                // A legacy progress-only reply has ids in place of titles.
                || (previous.steps.len() == plan.steps.len()
                    && previous.steps.iter().all(|step| {
                        step.text == step.id
                            && !step.id.chars().all(|c| c.is_ascii_digit())
                            && step_index(plan, &step.id).is_some()
                    }))
        });
        if !preserves_details {
            items[index].details.clear();
        }
        items[index].plan = Some(plan.clone());
    }
    items
}

use willdeep_runtime_protocol::{
    ATTACHED_CONTEXT_HEADER, USER_MESSAGE_BOUNDARY as USER_TEXT_BOUNDARY,
};

/// The desktop composer escapes this boundary inside attachments. Require the
/// exact protocol header and a standalone boundary, never guess from skill names
/// or an ordinary sentence that happens to mention the protocol.
pub fn user_authored_text(content: &str) -> Option<&str> {
    let normalized = content.trim_start();
    let (header, _) = normalized.split_once('\n')?;
    if header.trim_end_matches('\r') != ATTACHED_CONTEXT_HEADER {
        return None;
    }
    let mut offset = 0;
    for line in normalized.split_inclusive('\n') {
        offset += line.len();
        if line.trim_end_matches(['\r', '\n']) == USER_TEXT_BOUNDARY {
            return Some(normalized[offset..].trim());
        }
    }
    None
}

/// Display-only projection. Persisted prompts and model context remain intact.
/// Recognize complete host routing envelopes at the end, never arbitrary XML
/// snippets, inline examples, incomplete blocks, or fenced user quotations.
pub fn visible_user_text(content: &str) -> &str {
    let text = user_authored_text(content).unwrap_or(content);
    // `/goal` 的持久目标包装是给模型看的，聊天区只留用户自己写的那句。
    // 只认 TUI 拼出来的完整块，半截或代码围栏里引用的一律原样保留。
    let text = strip_goal_envelope(text);
    // `$技能` 会把 SKILL.md 全文拼进发给模型的提示词；聊天区只留用户写的那句。
    let text = strip_explicit_skills(text);
    // TUI `!` 快捷 Shell 命令的上下文只给模型看，聊天区只留用户自己写的那句。
    let text = strip_local_shell_context(text);
    let Some((authored, envelope)) = text.rsplit_once("\n\n<runtime-route ") else {
        return text;
    };
    if authored.matches("```").count() % 2 != 0 {
        return text;
    }
    let Some((attributes, body)) = envelope.split_once(">\n") else {
        return text;
    };
    if !attributes.starts_with("tier=\"")
        || !attributes.contains("\" profile=\"")
        || !attributes.contains("\" confidence=\"")
        || !attributes.ends_with('"')
    {
        return text;
    }
    let bounded = body.starts_with("The runtime classified this as bounded `")
        && body.ends_with(" work. Compile a task packet, keep read_files separate from write_files, and delegate it before doing the implementation in the parent. Give a verifier whenever completion is command-decidable.\n</runtime-route>");
    let worker = attributes.starts_with("tier=\"worker\"")
        && body.starts_with("The runtime dispatched this bounded read-only preflight before the standard model. Use the report as evidence, verify citations when needed, and answer without re-reading the same material unless it is incomplete.\n<worker-report>\n")
        && body.ends_with("\n</worker-report>\n</runtime-route>");
    if bounded || worker { authored } else { text }
}

/// Display-only projection for goal-mode replies. The model opens its final
/// reply with a status tag (see `GOAL_COMPLETE_MARKER`) so the engine can tell
/// the goal was met; the tag is protocol, the rest is prose for the user.
/// Stored messages keep the tag for the engine, feedback signals and audits —
/// only the projection drops it. Tags elsewhere in the text stay untouched: the
/// engine only honours a leading one, so anything else is the model's own words.
pub fn visible_assistant_text(content: &str) -> &str {
    let trimmed = content.trim_start();
    let Some(rest) = trimmed.strip_prefix("<goal-status>") else {
        return content;
    };
    let Some((_, after)) = rest.split_once("</goal-status>") else {
        return content;
    };
    after.trim_start()
}

/// 去掉 `/goal` 提交时拼在前面的目标块，返回用户写的那句。
///
/// 块必须从头开始、单独成段，正文也不能落在未闭合的代码围栏里，
/// 否则用户自己贴的一段 `<goal>` 示例会被误删。
/// 去掉 `$技能` 展开出来的 `<explicit_skill>` 块，只留用户写的部分。
///
/// 块由 TUI 拼在提示词前面，每块独占一段、以空行分隔。半截块、或正文落在
/// 未闭合代码围栏里的，一律原样保留，避免误删用户自己贴的示例。
fn strip_explicit_skills(text: &str) -> &str {
    let mut rest = text;
    loop {
        let Some(after_open) = rest.strip_prefix("<explicit_skill name=\"") else {
            return rest;
        };
        let Some((_, after_block)) = after_open.split_once("</explicit_skill>") else {
            return rest;
        };
        let Some(authored) = after_block.strip_prefix("\n\n").or_else(|| {
            after_block
                .strip_prefix('\n')
                .filter(|authored| authored.is_empty())
        }) else {
            return rest;
        };
        if authored.matches("```").count() % 2 != 0 {
            return rest;
        }
        rest = authored;
    }
}

/// 去掉 TUI `!` 本地 Shell 命令拼在前面的 `<local_shell>` 上下文块，只留用户自己写的正文。
fn strip_local_shell_context(text: &str) -> &str {
    let mut rest = text;
    loop {
        let Some(after_open) = rest.strip_prefix("<local_shell command=\"") else {
            return rest;
        };
        let Some((_, after_block)) = after_open.split_once("\n</local_shell>") else {
            return rest;
        };
        let Some(authored) = after_block.strip_prefix("\n\n").or_else(|| {
            after_block
                .strip_prefix('\n')
                .filter(|authored| authored.is_empty())
        }) else {
            return rest;
        };
        if authored.matches("```").count() % 2 != 0 {
            return rest;
        }
        rest = authored;
    }
}

fn strip_goal_envelope(text: &str) -> &str {
    let rest = text
        .strip_prefix("<goal>\n")
        .and_then(|rest| {
            rest.split_once("\n</goal>\nContinue until this goal is genuinely complete.\n\n")
        })
        .map(|(_, authored)| authored);
    match rest {
        Some(authored) if authored.matches("```").count() % 2 == 0 => authored,
        _ => text,
    }
}

/// A successful host control receipt contains a complete typed run snapshot.
/// Read tool output and arbitrary model prose never create workflow cards.
fn workflow_receipt(content: &str) -> Option<crate::workflow::WorkflowRun> {
    let value: serde_json::Value = serde_json::from_str(content).ok()?;
    if value.get("is_error").and_then(serde_json::Value::as_bool) == Some(true) {
        return None;
    }
    serde_json::from_value(value.get("workflow")?.clone()).ok()
}

fn item(role: &'static str, content: String, attachment_count: usize) -> ConversationItem {
    ConversationItem {
        message_index: None,
        role,
        content,
        attachment_count,
        attachment_reference: None,
        plan: None,
        workflow: None,
        details: Vec::new(),
        tools: Vec::new(),
        model: None,
        metadata: None,
    }
}

/// Content-addressed references cannot silently select another message after compression or rewind.
pub fn attachment_reference(attachments: &[crate::types::MessageAttachment]) -> Option<String> {
    use sha2::{Digest, Sha256};
    if attachments.is_empty() {
        return None;
    }
    struct HashWriter(Sha256);
    impl std::io::Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = HashWriter(Sha256::new());
    serde_json::to_writer(&mut writer, attachments).ok()?;
    Some(format!("{:x}", writer.0.finalize()))
}

/// 这段回复是不是只由计划围栏组成。TUI 的简洁模式据此决定它进计划卡片
/// 还是进那一行状态：围栏要原位更新卡片，普通中途文字只替换状态行。
pub fn is_plan_reply(content: &str) -> bool {
    parse_plan_reply(content, None).is_some()
}

/// Parse only complete, explicitly typed fences. Ordinary prose, user-pasted
/// examples, unclosed streams and unknown statuses are never consumed.
pub fn parse_plan_reply(content: &str, existing: Option<&Plan>) -> Option<(Plan, bool)> {
    let mut plan = existing.cloned();
    let mut new_plan = false;
    let mut found = false;
    let mut lines = content.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if !trimmed.starts_with("```") {
            continue;
        }
        let kind = trimmed.strip_prefix("```")?;
        if kind != "plan" && kind != "progress" {
            return None;
        }
        let mut body = Vec::new();
        let mut closed = false;
        for line in lines.by_ref() {
            if line.trim() == "```" {
                closed = true;
                break;
            }
            if !line.trim().is_empty() {
                body.push(line.trim());
            }
        }
        if !closed || body.is_empty() {
            return None;
        }
        if kind == "plan" {
            let steps = body
                .iter()
                .enumerate()
                .map(|(index, line)| {
                    let (number, text) = line.split_once(". ")?;
                    if number.parse::<usize>().ok()? != index + 1 || text.trim().is_empty() {
                        return None;
                    }
                    Some(PlanStep {
                        id: number.to_owned(),
                        text: text.to_owned(),
                        status: StepStatus::Pending,
                        detail: None,
                        depends_on: Vec::new(),
                        job_id: None,
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            plan = Some(Plan {
                summary: String::new(),
                steps,
            });
            new_plan = true;
        } else {
            let updates = body
                .iter()
                .map(|line| parse_update(line))
                .collect::<Option<Vec<_>>>()?;
            if let Some(plan) = plan.as_mut() {
                let indices = updates
                    .iter()
                    .map(|(key, _)| step_index(plan, key))
                    .collect::<Option<Vec<_>>>()?;
                for ((_, status), index) in updates.into_iter().zip(indices) {
                    plan.steps[index].status = status;
                }
            } else {
                plan = Some(Plan {
                    summary: String::new(),
                    steps: updates
                        .into_iter()
                        .map(|(id, status)| PlanStep {
                            text: id.clone(),
                            id,
                            status,
                            detail: None,
                            depends_on: Vec::new(),
                            job_id: None,
                        })
                        .collect(),
                });
            }
        }
        found = true;
    }
    found.then_some((plan?, new_plan))
}

fn parse_update(line: &str) -> Option<(String, StepStatus)> {
    let (id, status) = line.split_once(':').or_else(|| line.split_once(". "))?;
    let id = id.trim();
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    let status =
        serde_json::from_value(serde_json::Value::String(status.trim().to_owned())).ok()?;
    Some((id.to_owned(), status))
}

fn step_index(plan: &Plan, key: &str) -> Option<usize> {
    plan.steps
        .iter()
        .position(|step| step.id == key)
        .or_else(|| {
            key.parse::<usize>()
                .ok()
                .filter(|index| *index > 0 && *index <= plan.steps.len())
                .map(|index| index - 1)
        })
        .or_else(|| {
            plan.steps.iter().position(|step| {
                step.text
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                    .any(|word| word == key)
            })
        })
}

#[cfg(test)]
mod tests;
