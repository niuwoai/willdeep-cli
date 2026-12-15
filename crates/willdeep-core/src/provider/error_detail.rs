//! Bounded diagnostic text shared by Provider failures and private Web summaries.
//! Never serialize an upstream event or request body to explain an error.
use super::ProviderError;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub const MAX_ERROR_DETAIL_CHARS: usize = 1_200;
const MAX_ERROR_INPUT_CHARS: usize = 32_000;
const REDACTED: &str = "[REDACTED]";

static PRIVATE_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)-----BEGIN [^-]+-----.*?(?:-----END [^-]+-----|$)")
        .expect("valid private block pattern")
});
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?ix)(?:[\"']?\b(?:authorization|proxy-authorization|api[_-]?key|access[_-]?token|refresh[_-]?token|token|pass(?:word|wd)|secret|cookie|set-cookie)[\"']?\s*[:=]\s*)(?:\"[^\"]*(?:\"|$)|'[^']*(?:'|$)|(?:bearer|basic)\s+[^\s,;}]+|[^\s,;}]+)"#)
        .expect("valid credential pattern")
});
static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(?:https?|wss?|file)://[^\s\"'<>]+"#).expect("valid address pattern")
});
static QUOTED_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?:\"(?:/|[A-Za-z]:[\\/]|\\\\)[^\"]*(?:\"|$)|'(?:/|[A-Za-z]:[\\/]|\\\\)[^']*(?:'|$))"#,
    )
    .expect("valid quoted path pattern")
});
static PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:[A-Za-z]:[\\/]|\\\\|~/|/)[^\s\"'<>),;\]}]+"#).expect("valid path pattern")
});
static PRIVATE_PAYLOAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)\b(?:command|arguments|request_body|request|prompt|messages|output|report|headers)[\"']?\s*[:=]\s*.*"#)
        .expect("valid private payload pattern")
});
static JWT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b").expect("valid JWT pattern")
});

/// This projection carries only explanatory text, with credentials, addresses,
/// local paths and explicitly labelled request/command payloads removed.
/// Structured suffixes contribute only their code/type/message scalar fields.
pub fn safe_error_detail(message: &str) -> String {
    let bounded: String = message.chars().take(MAX_ERROR_INPUT_CHARS).collect();
    let selected = if let Some(start) = bounded.find('{') {
        // HTTP failures often contain a JSON body after a status/context prefix.
        // An unparseable object is still private data, never a text fallback.
        let prefix = &bounded[..start];
        match serde_json::from_str::<Value>(&bounded[start..]) {
            Ok(value) => format!(
                "{prefix}{}",
                selected_fields(value.get("error").unwrap_or(&value))
            ),
            Err(_) => format!("{prefix}{REDACTED}"),
        }
    } else {
        bounded
    };
    let selected = PRIVATE_BLOCK.replace_all(&selected, REDACTED);
    let selected = CREDENTIAL.replace_all(&selected, REDACTED);
    let selected = ADDRESS.replace_all(&selected, "[address]");
    let selected = QUOTED_PATH.replace_all(&selected, "[path]");
    let selected = PATH.replace_all(&selected, "[path]");
    let selected = PRIVATE_PAYLOAD.replace_all(&selected, REDACTED);
    let selected = JWT.replace_all(&selected, REDACTED);
    let selected = crate::judge::redact_credentials(&selected);
    let normalized = selected
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>();
    let normalized = normalized.trim();
    let mut result = normalized
        .chars()
        .take(MAX_ERROR_DETAIL_CHARS)
        .collect::<String>();
    if normalized.chars().count() > MAX_ERROR_DETAIL_CHARS {
        result.pop();
        result.push('…');
    }
    result
}

fn selected_fields(error: &Value) -> String {
    ["code", "type", "message"]
        .into_iter()
        .filter_map(|key| error.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(": ")
}

pub(super) fn stream_error(event: &Value, fallback: &str) -> ProviderError {
    let nested = event.get("error").filter(|value| !value.is_null());
    let detail = stream_error_detail(event, fallback);
    let retryable = nested.is_none_or(Value::is_object) && stream_event_can_retry(event, nested);
    ProviderError::StreamEvent { detail, retryable }
}

fn stream_event_can_retry(event: &Value, nested: Option<&Value>) -> bool {
    let mut temporary = false;
    let mut generic_api_error = false;
    for value in std::iter::once(event)
        .chain(nested)
        .flat_map(|value| {
            ["code", "type"]
                .into_iter()
                .filter_map(|field| value.get(field))
        })
        .filter(|value| !value.is_null())
    {
        match value.as_str().map(str::trim) {
            Some("internal_error" | "server_error" | "overloaded_error") => temporary = true,
            Some("api_error") => generic_api_error = true,
            Some("error" | "") => {}
            // A conflicting specific or malformed code must not be overridden
            // by a generic category or by a phrase in the upstream message.
            _ => return false,
        }
    }
    temporary
        || (generic_api_error
            && error_field(event, nested, "message").is_some_and(|message| {
                transient_api_message(&safe_error_detail(message).to_ascii_lowercase())
            }))
}

pub(crate) fn is_transient_stream_transport(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower == "sse ended inside an event"
        || lower == "model stream ended without a completion event"
        || matches!(
            lower.as_str(),
            "unexpected eof" | "connection reset by peer"
        )
        || lower.starts_with("connection lost mid-reply")
        || lower
            .strip_prefix("provider emitted a stream error: api_error: ")
            .is_some_and(transient_api_message)
}

fn transient_api_message(detail: &str) -> bool {
    // Relays may prepend a short provider and transport identifier. Match
    // specific failure shapes, never a free-standing status or "retry" hint.
    static GATEWAY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"^(?:[a-z0-9._-]{1,64}: ){0,3}(?:post "\[address\]": (?:eof|dial tcp: lookup [^:\s]{1,255}: no such host) \(502:|the socket connection was closed unexpectedly \(http 503\))"#,
        )
        .expect("valid stream gateway error pattern")
    });
    matches!(detail, "unexpected eof" | "connection reset by peer")
        || detail.starts_with("connection lost mid-reply")
        || detail.starts_with("codex: connection lost mid-reply")
        || GATEWAY.is_match(detail)
}

fn error_field<'a>(event: &'a Value, nested: Option<&'a Value>, field: &str) -> Option<&'a str> {
    nested
        .and_then(|value| value[field].as_str())
        .or_else(|| event[field].as_str())
}

fn stream_error_detail(event: &Value, fallback: &str) -> String {
    let nested = event.get("error").filter(|value| value.is_object());
    let fields = ["code", "type", "message"]
        .into_iter()
        .filter_map(|field| error_field(event, nested, field))
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "error")
        .collect::<Vec<_>>()
        .join(": ");
    let detail = safe_error_detail(&fields);
    if detail.is_empty() {
        return fallback.to_owned();
    }
    // 上游的 message 常常已经把同一句套了一遍（网关把我们的错误原文塞回 message），
    // 再拼一次 fallback 就会整段重复显示。detail 已经以 fallback 开头就不再加。
    if detail.starts_with(fallback) {
        detail
    } else {
        format!("{fallback}: {detail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserves_explanation_without_event_or_request_body() {
        let detail = stream_error_detail(
            &json!({
                "code": "context_length_exceeded", "type": "invalid_request_error",
                "message": "Maximum context length is 8192 tokens; received 9200",
                "request": {"messages": "private conversation"}, "debug": "private provider internals"
            }),
            "Provider stream failed",
        );
        assert!(detail.contains("context_length_exceeded"));
        assert!(detail.contains("received 9200"));
        assert!(!detail.contains("private"));
        assert_eq!(
            stream_error_detail(&json!({"message": {"request": "private"}}), "fallback"),
            "fallback"
        );
    }

    /// 网关把我们自己的错误原文塞回 message 时，不能再套一遍前缀。
    #[test]
    fn a_message_that_already_starts_with_the_fallback_is_not_repeated() {
        let repeated = stream_error_detail(
            &json!({"message": "provider emitted a stream error: invalid provider response: quota"}),
            "provider emitted a stream error",
        );
        assert_eq!(
            repeated,
            "provider emitted a stream error: invalid provider response: quota"
        );
        assert_eq!(
            repeated.matches("provider emitted a stream error").count(),
            1
        );
    }

    #[test]
    fn removes_json_credentials_paths_addresses_and_payloads() {
        let secret = ["test", "credential", "value"].join("-");
        let error = format!(
            r#"HTTP 401: {{"error":{{"message":"Authentication failed token={secret} at /Users/fixture/private.txt via https://example.invalid/request?token={secret}"}},"request":{{"prompt":"private prompt"}}}}"#
        );
        let detail = safe_error_detail(&error);
        assert!(detail.contains("Authentication failed"));
        for private in [
            &secret,
            "/Users/fixture",
            "example.invalid",
            "private prompt",
        ] {
            assert!(!detail.contains(private), "private field leaked");
        }
        let credential_key = ["pass", "word"].concat();
        let error = format!(
            r#"Failure: {credential_key}='{secret}' Authorization: Bearer {secret} C:\Users\fixture\private.txt command=deploy --private-argument confidential"#
        );
        let detail = safe_error_detail(&error);
        for private in [&secret, "fixture", "private-argument", "confidential"] {
            assert!(!detail.contains(private), "private field leaked");
        }
        assert!(
            !safe_error_detail(r#"cannot open "/Users/test user/private config""#)
                .contains("private config")
        );
    }

    #[test]
    fn malformed_structured_errors_and_multibyte_limits_are_safe() {
        let detail = safe_error_detail("request failed: {\"messages\":\"private unfinished");
        assert_eq!(detail, "request failed: [REDACTED]");
        let detail = safe_error_detail(&"配额不足。".repeat(MAX_ERROR_DETAIL_CHARS));
        assert_eq!(detail.chars().count(), MAX_ERROR_DETAIL_CHARS);
        assert!(detail.ends_with('…'));
        assert_eq!(
            safe_error_detail("  provider\n rejected\t model  "),
            "provider rejected model"
        );
    }
}
