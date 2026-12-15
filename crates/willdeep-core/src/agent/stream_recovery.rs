use crate::provider::ProviderError;
use crate::types::{Message, MessageSource, Role, ToolCall};
use std::collections::HashSet;
use std::time::Duration;

pub(super) const MAX_RECOVERIES: usize = 2;
pub(super) const INSTRUCTION: &str = "[stream-recovery] The previous model response was interrupted. Continue the current task from the saved conversation and tool results. The partial text has already been delivered. Continue where it stopped without restating it or treating it as proof of completion. No tool calls from the interrupted response were executed. Do not repeat completed operations. Inspect saved results and reconcile uncertain effects before retrying any operation.";

pub(super) const REPLAY_SKIPPED: &str = "[stream-recovery] The repeated tool calls already have results in the saved history and were not run again. Continue from those results or report the remaining work.";

pub(super) fn delay(attempt: usize) -> Duration {
    Duration::from_secs(1 << attempt.saturating_sub(1).min(1))
}

pub(super) fn checkpoint_resume(history: &[Message]) -> bool {
    history.last().is_some_and(|last| {
        last.source == Some(MessageSource::HostInstruction)
            && last.content.starts_with("[execution-recovery]")
    })
}

/// A new generation usually allocates fresh IDs. Check receipts in the
/// durable transcript, even when the request used a compacted history.
/// A missing or uncertain receipt still takes the explicit approval path.
pub(super) fn discard_replays(history: &[Message], calls: &mut Vec<ToolCall>) -> bool {
    let mut saved_ids = HashSet::new();
    let mut effects = HashSet::new();
    let mut batch = HashSet::new();
    for (index, message) in history.iter().enumerate().rev() {
        if message.source == Some(MessageSource::OperatorInput)
            && !checkpoint_resume(&history[..index])
        {
            break;
        }
        if message.role == Role::Tool {
            if let Some(id) = message.tool_call_id.as_deref() {
                saved_ids.insert(id);
                if !message
                    .content
                    .starts_with(super::uncertain::UNKNOWN_RESULT)
                    && !message.content.starts_with("tool error:")
                {
                    batch.insert(id);
                }
            }
            continue;
        }
        if message.role == Role::Assistant {
            effects.extend(
                message
                    .tool_calls
                    .iter()
                    .filter(|call| batch.contains(call.id.as_str()))
                    .filter_map(super::uncertain::effect_key),
            );
        }
        batch.clear();
    }
    let before = calls.len();
    calls.retain(|call| {
        !saved_ids.contains(call.id.as_str())
            && !super::uncertain::effect_key(call).is_some_and(|key| effects.contains(&key))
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
