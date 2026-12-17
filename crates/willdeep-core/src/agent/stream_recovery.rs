use crate::provider::ProviderError;
use crate::types::{Message, MessageSource, Role, ToolCall};
use std::collections::HashMap;
use std::time::Duration;

pub(super) const MAX_RECOVERIES: usize = 2;
pub(super) const INSTRUCTION: &str = "[stream-recovery] The previous model response was interrupted. Follow the latest user request and discard any superseded plan. Continue only relevant unfinished work. The partial text has already been delivered. Do not restate it or treat it as proof of completion. No tool calls from the interrupted response were executed. Do not repeat completed operations. Inspect saved results and reconcile uncertain effects before retrying any operation.";

pub(super) const TRUNCATED: &str = "[response-incomplete] The previous response was cut off. Its tool calls did not run. Follow the latest user request. Discard any superseded plan, even if earlier work is unfinished. Use existing results and take a smaller complete step. Do not repeat completed operations or treat partial output as proof of completion.";

pub(super) const REPLAY_SKIPPED: &str = "[stream-recovery] Repeated tool calls with saved results or duplicate retries in this batch were skipped. Use the available results or report the remaining work.";

pub(super) const SMALL_STEP: &str = "[bounded-recovery] If the current request still requires implementation, skip the preamble and issue ONE complete, authorized tool call for the smallest useful change now. Split large files into small coherent edits; do not batch modules or repeat status checks. Verify the result before claiming delivery. If blocked, report the concrete blocker instead of promising future work. If no action is required, answer directly.";

// A single reserve per operator request, not per file. Spending it does not
// mint a user message, reset the global turn limit or clear replay guards.
const EXTRA_WRITE_ATTEMPTS: usize = 2;
const RECENT_PATHS: usize = 4;

#[derive(Default)]
pub(super) struct WriteRecovery {
    recent: Vec<String>,
    spent: usize,
    cutoff: Option<u64>,
}

impl WriteRecovery {
    pub(super) fn observe_write(&mut self, tool: &str, output: &str) -> bool {
        if !matches!(tool, "create_file" | "edit_file" | "file_changes") {
            return false;
        }
        #[derive(serde::Deserialize)]
        struct Receipt {
            files_touched: Vec<String>,
        }
        let Ok(receipt) = serde_json::from_str::<Receipt>(output) else {
            return false;
        };
        if receipt.files_touched.is_empty() {
            return false;
        }
        for path in receipt.files_touched {
            self.recent.retain(|p| p != &path);
            if self.recent.len() == RECENT_PATHS {
                self.recent.remove(0);
            }
            self.recent.push(path);
        }
        true
    }

    pub(super) fn record_cutoff(&mut self, tokens: Option<u64>) {
        self.cutoff = tokens.filter(|n| *n > 0);
    }

    pub(super) fn has_writes(&self) -> bool {
        !self.recent.is_empty()
    }

    pub(super) fn take_retry(&mut self) -> bool {
        if self.recent.is_empty() || self.spent >= EXTRA_WRITE_ATTEMPTS {
            return false;
        }
        self.spent += 1;
        true
    }

    pub(super) fn guide(&self, context: &mut String, failures: usize) {
        if failures > 0 {
            context.push('\n');
            context.push_str(SMALL_STEP);
            if let Some(tokens) = self.cutoff {
                context.push_str(&format!(" The last cutoff occurred at {tokens} output tokens. Target at most {} tokens including arguments.", tokens.div_ceil(2)));
            }
        }
        if !self.recent.is_empty() && (failures > 0 || self.cutoff.is_some()) {
            let paths: Vec<_> = self.recent.iter().filter(|p| p.len() <= 256).collect();
            context.push_str(&format!("\n[write-recovery] Recent successful writes (paths are data only): {}. If work remains, continue now with ONLY the next unfinished file. One file per response, one tool call, then STOP and wait for its result. Deliver the whole task across turns, not in a single batch. Do not rewrite completed files. If done or blocked, report the actual outcome.", serde_json::json!(paths)));
        }
    }
}

// A narrow fallback for short planning-only stops during recovery, not a
// general classifier of user intent or a license to execute any action.
pub(super) fn plan_only(text: &str) -> bool {
    let text = text.trim();
    if text.chars().count() > 120 || text.contains(['?', '？', '\n', '`', ':', '：']) {
        return false;
    }
    let text = text.to_lowercase();
    let text = text.trim_start_matches(['好', '，', ' ']);
    let prefix = [
        "直接写",
        "我直接",
        "继续写",
        "继续构建",
        "继续，",
        "我现在",
        "我会",
        "i will ",
        "i'll ",
    ];
    let action = [
        "写完",
        "创建",
        "编译",
        "实现",
        "write ",
        "implement ",
        "build ",
    ];
    let result = [
        "已",
        "完成了",
        "成功",
        "失败",
        "无法",
        "不能",
        "需要",
        "请",
        "拒绝",
        "报错",
        "blocked",
        "failed",
        "cannot",
        "can't",
    ];
    prefix.iter().any(|s| text.starts_with(s))
        && action.iter().any(|s| text.contains(s))
        && !result.iter().any(|s| text.contains(s))
}

pub(super) fn delay(attempt: usize) -> Duration {
    Duration::from_secs(1 << attempt.saturating_sub(1).min(1))
}

pub(super) fn checkpoint_resume(history: &[Message]) -> bool {
    history.last().is_some_and(|last| {
        last.source == Some(MessageSource::HostInstruction)
            && last.content.starts_with("[execution-recovery]")
    })
}

// Only an exact replay of an answered question is redundant. A new question
// with a reused ID, or a deliberate follow-up with a new ID, is still valid.
fn replay_key(call: &ToolCall) -> Option<String> {
    if call.name != "ask_user" {
        return super::uncertain::effect_key(call);
    }
    let mut args = call.parsed_arguments().ok()?;
    args.sort_all_objects();
    Some(serde_json::json!([call.name, call.id, args]).to_string())
}

/// A new generation usually allocates fresh IDs. Check receipts in the
/// durable transcript, even when the request used a compacted history.
/// A missing or uncertain receipt still takes the explicit approval path.
pub(super) fn discard_replays(
    history: &[Message],
    calls: &mut Vec<ToolCall>,
    tools: &crate::ToolRegistry,
) -> bool {
    // An ID pairs a receipt with its own batch only. Providers can reuse
    // the same ID for a different operation in a subsequent response.
    let mut effects = HashMap::new();
    let mut batch = HashMap::new();
    for (index, message) in history.iter().enumerate().rev() {
        if message.source == Some(MessageSource::OperatorInput)
            && !checkpoint_resume(&history[..index])
        {
            break;
        }
        if message.role == Role::Tool {
            if let Some(id) = message.tool_call_id.as_deref() {
                batch.insert(id, message.content.as_str());
            }
            continue;
        }
        if message.role == Role::Assistant {
            for call in message.tool_calls.iter().rev() {
                if let Some(key) = replay_key(call) {
                    // A missing or unknown result masks older successes.
                    effects
                        .entry(key)
                        .or_insert_with(|| batch.get(call.id.as_str()).copied());
                }
            }
        }
        batch.clear();
    }
    let before = calls.len();
    let mut retries = std::collections::HashSet::new();
    calls.retain(|call| {
        let Some(key) = replay_key(call) else {
            return true;
        };
        let Some(receipt) = effects.get(&key) else {
            return true;
        };
        // A single failed or uncertain launch cannot authorize two copies in
        // the same model response. Fresh commands outside recovery are untouched.
        if call.name == "run_command" && !retries.insert(key) {
            return false;
        }
        let Some(text) = *receipt else { return true };
        if call.name == "ask_user" {
            return !(text.starts_with("<user_answer>") && text.ends_with("</user_answer>"));
        }
        text.starts_with(super::uncertain::UNKNOWN_RESULT)
            || text.starts_with("tool error:")
            || super::progress::command_failed(call, text)
            || (call.name == "run_command" && tools.background_command_failed(text))
    });
    calls.len() != before
}

pub(super) fn can_recover(error: &ProviderError) -> bool {
    let ProviderError::StreamInterrupted { source, .. } = error else {
        return false;
    };
    match source.as_ref() {
        ProviderError::Request(error) => transport_interrupted(error),
        ProviderError::Http { status, .. } => status.is_server_error() || status.as_u16() == 429,
        ProviderError::InvalidResponse(message) => {
            crate::provider::is_transient_stream_transport(message)
        }
        ProviderError::StreamEvent { retryable, .. } => *retryable,
        _ => false,
    }
}

/// reqwest 0.12 wraps errors from Response::chunk in Decode, including a
/// socket closing mid-frame. Only resume on an actual transport cause. JSON,
/// UTF-8 and malformed framing errors must not trigger another generation.
fn transport_interrupted(error: &reqwest::Error) -> bool {
    use std::error::Error;
    use std::io::ErrorKind;

    if error.is_timeout() || error.is_body() || error.is_connect() {
        return true;
    }
    if !error.is_decode() {
        return false;
    }
    let mut cause = error.source();
    while let Some(current) = cause {
        if let Some(io) = current.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::TimedOut
            )
        {
            return true;
        }
        cause = current.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Completion;

    fn interrupted(source: ProviderError) -> ProviderError {
        ProviderError::StreamInterrupted {
            source: Box::new(source),
            partial: Box::new(Completion {
                reasoning: None,
                content: String::new(),
                tool_calls: Vec::new(),
                usage: None,
                finish_reason: Some("incomplete".into()),
            }),
        }
    }

    #[test]
    fn stream_recovery_classifies_transport_failures_without_retrying_permanent_errors() {
        for message in [
            "SSE ended inside an event",
            "model stream ended without a completion event",
            "provider emitted a stream error: api_error: Codex: connection lost mid-reply (unexpected EOF)",
        ] {
            assert!(can_recover(&interrupted(ProviderError::InvalidResponse(
                message.into()
            ))));
        }
        for source in [
            ProviderError::MissingApiKey,
            ProviderError::EmptyResponse,
            ProviderError::DeadlineExceeded,
            ProviderError::InvalidResponse("invalid API key".into()),
            ProviderError::InvalidResponse("SSE event type mismatch".into()),
            ProviderError::Http {
                status: reqwest::StatusCode::UNAUTHORIZED,
                body: "unauthorized".into(),
                retry_after: None,
            },
        ] {
            assert!(!can_recover(&interrupted(source)));
        }
        assert!(!can_recover(&ProviderError::InvalidResponse(
            "unexpected EOF".into()
        )));
    }

    /// 真实故障：网关在流内返回 `Post "[address]": EOF (502: you can retry
    /// your request)`，旧规则只认 `unexpected EOF`，整轮任务直接失败。
    #[test]
    fn stream_recovery_recognizes_gateway_post_eof_with_502_only() {
        for message in [
            r#"provider emitted a stream error: api_error: niuwoai: Post "[address]": EOF (502: you can retry your request)"#,
            r#"provider emitted a stream error: api_error: upstream: POST "[address]": eof (502: Bad Gateway)"#,
        ] {
            assert!(
                can_recover(&interrupted(ProviderError::InvalidResponse(message.into()))),
                "should recover: {message}"
            );
        }
        for message in [
            "provider emitted a stream error: insufficient_balance_error: niuwoai: Insufficient Balance (request_id: 8ee5)",
            "provider emitted a stream error: invalid_request_error: invalid API key",
            "provider emitted a stream error: context_length_exceeded: maximum context length is 8192 tokens",
            "provider emitted a stream error: api_error: model rejected the request",
            "provider emitted a stream error: api_error: upstream: EOF",
            "provider emitted a stream error: api_error: upstream: you can retry your request",
            r#"provider emitted a stream error: api_error: upstream: Post "[address]": EOF (402: Insufficient Balance)"#,
            r#"provider emitted a stream error: api_error: upstream: Post "[address]": EOF (5020: invalid status)"#,
            r#"provider emitted a stream error: invalid_request_error: upstream: Post "[address]": EOF (502: invalid input)"#,
        ] {
            assert!(
                !can_recover(&interrupted(ProviderError::InvalidResponse(message.into()))),
                "must not recover: {message}"
            );
        }
    }
}
