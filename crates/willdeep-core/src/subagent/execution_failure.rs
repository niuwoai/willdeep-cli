//! Stable, non-sensitive categories for the local execution statistics page.

use serde::{Deserialize, Serialize};

use crate::AgentError;
use crate::provider::ProviderError;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    ExecutionTimeout,
    ModelTimeout,
    ModelInternal,
    ModelRateLimit,
    ModelAuth,
    ModelNetwork,
    ModelResponse,
    ModelConfiguration,
    ToolFailure,
    LocalState,
    VerificationFailed,
}

impl FailureReason {
    pub(super) fn from_error(error: &AgentError) -> Option<Self> {
        match error {
            AgentError::Provider(error) => Some(Self::from_provider(error)),
            AgentError::EmptyResponse => Some(Self::ModelResponse),
            AgentError::Tool(_) => Some(Self::ToolFailure),
            AgentError::Checkpoint(_)
            | AgentError::VerificationSnapshot(_)
            | AgentError::InstanceIdentity(_) => Some(Self::LocalState),
            AgentError::Subagent(message) => Self::from_report(message),
            _ => None,
        }
    }

    fn from_provider(error: &ProviderError) -> Self {
        match error {
            ProviderError::StreamInterrupted { source, .. }
            | ProviderError::RetryDeferred { source, .. } => Self::from_provider(source),
            ProviderError::Http { status, .. } => Self::from_http(status.as_u16()),
            ProviderError::DeadlineExceeded => Self::ModelTimeout,
            ProviderError::Request(error) if error.is_timeout() => Self::ModelTimeout,
            ProviderError::Request(_) => Self::ModelNetwork,
            ProviderError::InvalidResponse(detail) | ProviderError::StreamEvent { detail, .. } => {
                Self::from_stream_detail(detail)
            }
            ProviderError::EmptyResponse | ProviderError::EmptyResponseWithUsage(_) => {
                Self::ModelResponse
            }
            ProviderError::MissingApiKey => Self::ModelAuth,
            _ => Self::ModelConfiguration,
        }
    }

    fn from_http(status: u16) -> Self {
        match status {
            401 | 403 => Self::ModelAuth,
            408 | 504 => Self::ModelTimeout,
            429 => Self::ModelRateLimit,
            500..=599 => Self::ModelInternal,
            _ => Self::ModelResponse,
        }
    }

    fn from_stream_detail(detail: &str) -> Self {
        let detail = detail.to_ascii_lowercase();
        let detail = [
            "provider stream error: ",
            "provider emitted a stream error: ",
            "anthropic stream emitted an error: ",
            "responses stream emitted an error: ",
            "responses generation failed: ",
        ]
        .into_iter()
        .find_map(|prefix| detail.strip_prefix(prefix))
        .unwrap_or(&detail);
        // The streamer puts the code and type ahead of the free-form message.
        // A keyword mentioned later in the message must not override either.
        for field in detail.splitn(3, ": ").take(2) {
            match field.trim() {
                "rate_limit_error" | "rate_limit_exceeded" | "rate_limit" => {
                    return Self::ModelRateLimit;
                }
                "authentication_error" | "permission_error" => return Self::ModelAuth,
                "internal_error"
                | "internal server error"
                | "server_error"
                | "api_error"
                | "overloaded_error" => return Self::ModelInternal,
                _ => {}
            }
        }
        Self::ModelResponse
    }

    /// Historical reports are not structured. Only interpret host-owned
    /// error prefixes; never return or persist the report text itself.
    pub fn from_report(report: &str) -> Option<Self> {
        let line = report.lines().next()?.trim();
        let line = line.strip_prefix("subagent failed: ").unwrap_or(line);
        let line = line
            .strip_prefix("provider stream interrupted: ")
            .unwrap_or(line);
        if line.starts_with("subagent timed out after ")
            || line.starts_with("Agent run reached its execution timeout;")
            || line.starts_with("Parent integration deadline reached;")
        {
            Some(Self::ExecutionTimeout)
        } else if let Some(detail) = line.strip_prefix("invalid provider response: ") {
            Some(Self::from_stream_detail(detail))
        } else if let Some(detail) = line.strip_prefix("provider returned HTTP ") {
            let status = detail
                .split_once(':')?
                .0
                .split_whitespace()
                .next()?
                .parse()
                .ok()?;
            Some(Self::from_http(status))
        } else if line.starts_with("provider request deadline exceeded") {
            Some(Self::ModelTimeout)
        } else if line.starts_with("provider request failed: ") {
            Some(Self::ModelNetwork)
        } else if line.starts_with("provider response did not include a completion") {
            Some(Self::ModelResponse)
        } else if line.starts_with("cannot persist agent execution checkpoint:") {
            Some(Self::LocalState)
        } else if line.starts_with("worker did not reach a verified pass:") {
            Some(Self::VerificationFailed)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn historical_reports_only_export_known_categories() {
        let cases = [
            (
                "provider stream interrupted: invalid provider response: provider stream error: internal_error: Internal server error",
                Some(FailureReason::ModelInternal),
            ),
            (
                "provider returned HTTP 429 Too Many Requests: private body",
                Some(FailureReason::ModelRateLimit),
            ),
            (
                "invalid provider response: Responses stream emitted an error: rate_limit_error: internal_error in a previous call",
                Some(FailureReason::ModelRateLimit),
            ),
            (
                "subagent failed: worker did not reach a verified pass: private command",
                Some(FailureReason::VerificationFailed),
            ),
            (
                "Agent run reached its execution timeout; workspace retained",
                Some(FailureReason::ExecutionTimeout),
            ),
            (
                "private task report\nprovider returned HTTP 429: example",
                None,
            ),
            ("internal_error in a fixture", None),
        ];
        for (report, expected) in cases {
            assert_eq!(FailureReason::from_report(report), expected, "{report}");
        }
    }
}
