use crate::provider::ProviderError;
use std::time::Duration;

pub(super) const MAX_RECOVERIES: usize = 2;
pub(super) const INSTRUCTION: &str = "[stream-recovery] The previous model response was interrupted. Continue the current task from the saved conversation and tool results. Its partial text is unfinished, not proof of completion. No tool calls from the interrupted response were executed. Do not repeat completed operations; inspect saved results and reconcile uncertain effects before retrying any operation.";

pub(super) fn delay(attempt: usize) -> Duration {
    Duration::from_secs(1 << attempt.saturating_sub(1).min(1))
}

pub(super) fn can_recover(error: &ProviderError) -> bool {
    let ProviderError::StreamInterrupted { source, .. } = error else {
        return false;
    };
    match source.as_ref() {
        ProviderError::Request(error) => {
            error.is_timeout() || error.is_body() || error.is_connect()
        }
        ProviderError::Http { status, .. } => status.is_server_error() || status.as_u16() == 429,
        ProviderError::InvalidResponse(message) => is_transient_stream_failure(message),
        _ => false,
    }
}

fn is_transient_stream_failure(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower == "sse ended inside an event"
        || lower == "model stream ended without a completion event"
        || lower.contains("connection lost mid-reply")
        || lower.contains("connection reset by peer")
        || lower.contains("unexpected eof")
        || is_gateway_post_eof(&lower)
}

fn is_gateway_post_eof(lower: &str) -> bool {
    // 网关把上游 POST 遭遇的 EOF 和 502 写进 SSE 错误正文，URL 已被脱敏。
    // 必须同时匹配请求和状态形态，不能把任意 EOF、数字或重试提示当作可恢复错误。
    lower
        .strip_prefix("provider emitted a stream error: api_error: ")
        .and_then(|detail| detail.split_once(": "))
        .is_some_and(|(_, cause)| cause.starts_with(r#"post "[address]": eof (502:"#))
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
