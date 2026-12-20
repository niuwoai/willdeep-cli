//! Independent, approval-gated search. No DNS, probes or credential lookup in status.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{ToolError, ToolRegistry, WebSearchArgs};

mod response;
mod transport;

const DEFAULT_COUNT: usize = 8;
const MAX_COUNT: usize = 20;
const MAX_QUERY_BYTES: usize = 16 * 1024;
const SEARCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SearchBackend {
    #[default]
    Auto,
    Disabled,
    Searxng,
}

/// Resolved runtime settings. Only the CLI resolves environment references.
/// `Auto` uses the legacy `with_web_tools` configuration; explicit SearXNG never does.
#[derive(Clone, Default)]
pub struct SearchSettings {
    pub backend: SearchBackend,
    pub api_base: Option<String>,
    pub api_key: Option<String>,
    pub allow_private_endpoint: bool,
}

impl fmt::Debug for SearchSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchSettings")
            .field("backend", &self.backend)
            .field("api_base", &self.api_base.as_ref().map(|_| "[configured]"))
            .field("api_key", &self.api_key.as_ref().map(|_| "[redacted]"))
            .field("allow_private_endpoint", &self.allow_private_endpoint)
            .finish()
    }
}

impl SearchSettings {
    /// Syntactic validation only. Never resolves a host or checks credentials online.
    pub fn validate(&self) -> Result<(), String> {
        if self.backend != SearchBackend::Searxng {
            if self.api_base.is_some() || self.api_key.is_some() {
                return Err(
                    "search.api_base and search.api_key_env require backend=searxng".into(),
                );
            }
            return Ok(());
        }
        let base = self
            .api_base
            .as_deref()
            .ok_or("search.api_base is required for backend=searxng")?;
        parse_endpoint(base, Backend::Searxng).map_err(|e| e.to_string())?;
        if self.api_key.as_deref().is_some_and(|key| {
            key.trim().is_empty()
                || reqwest::header::HeaderValue::from_str(&format!("Bearer {key}")).is_err()
        }) {
            return Err(
                "search.api_key_env must resolve to a nonempty valid HTTP credential".into(),
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    Searxng,
    SomeIm,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Self::Searxng => "searxng",
            Self::SomeIm => "some_im",
        }
    }
}

struct Endpoint<'a> {
    backend: Backend,
    url: reqwest::Url,
    key: Option<&'a str>,
    allow_private: bool,
}

impl ToolRegistry {
    pub fn with_search_settings(mut self, settings: SearchSettings) -> Self {
        self.search = settings;
        self
    }

    fn search_endpoint(&self) -> Result<Endpoint<'_>, ToolError> {
        self.search
            .validate()
            .map_err(|_| failure("invalid_configuration", "check the search configuration"))?;
        let (backend, base, key) = match self.search.backend {
            SearchBackend::Disabled => {
                return Err(failure("disabled", "search is disabled by configuration"));
            }
            SearchBackend::Searxng => (
                Backend::Searxng,
                self.search.api_base.as_deref().unwrap_or_default(),
                self.search.api_key.as_deref(),
            ),
            SearchBackend::Auto => {
                let config = self.web.as_ref().ok_or_else(|| {
                    failure(
                        "not_configured",
                        "configure [search] backend=searxng or a compatible SomeIm provider",
                    )
                })?;
                if config.api_key.is_empty() {
                    return Err(failure(
                        "missing_credential",
                        "configure the SomeIm credential",
                    ));
                }
                (
                    Backend::SomeIm,
                    config.some_im_base_url.as_str(),
                    Some(config.api_key.as_str()),
                )
            }
        };
        Ok(Endpoint {
            backend,
            url: parse_endpoint(base, backend)?,
            key,
            allow_private: self.search.allow_private_endpoint,
        })
    }

    pub(super) fn web_search_status(&self) -> Result<String, ToolError> {
        let status = match self.search_endpoint() {
            Ok(endpoint) => json!({
                "backend": endpoint.backend.name(),
                "state": "configured",
                "endpoint": endpoint.url.origin().ascii_serialization(),
                "authentication": if endpoint.key.is_some() { "configured" } else { "none" },
                "allow_private_endpoint": endpoint.allow_private,
                "network_checked": false,
                "message": "Configuration is present; connectivity and credentials have not been checked."
            }),
            Err(error) => json!({
                "backend": self.search.backend,
                "state": match self.search.backend {
                    SearchBackend::Disabled => "disabled",
                    SearchBackend::Auto if self.web.is_none() => "not_configured",
                    _ => "invalid_configuration",
                },
                "network_checked": false,
                "message": error.to_string(),
            }),
        };
        serde_json::to_string_pretty(&status)
            .map_err(|_| failure("encoding", "cannot encode search status"))
    }

    pub(super) async fn web_search(&self, args: WebSearchArgs) -> Result<String, ToolError> {
        let query = args.query.trim();
        if query.is_empty() || query.len() > MAX_QUERY_BYTES {
            return Err(failure(
                "invalid_query",
                "query must contain 1 to 16384 UTF-8 bytes",
            ));
        }
        let endpoint = self.search_endpoint()?;
        let count = args.count.unwrap_or(DEFAULT_COUNT).clamp(1, MAX_COUNT);
        // Approval precedes all DNS and socket work, including public-address checks.
        self.require_network_read_approval(&format!(
            "search using {} at {} for: {query}",
            endpoint.backend.name(),
            endpoint.url.origin().ascii_serialization(),
        ))
        .await?;
        let source = endpoint.url.origin().ascii_serialization();
        let bytes = transport::request(&endpoint, query, count, false, SEARCH_TIMEOUT).await?;
        response::format_results(&bytes, endpoint.backend, &source, count, endpoint.key)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ImageSearchArgs {
    query: String,
    count: Option<usize>,
}

pub(super) fn image_definition() -> crate::types::ToolDefinition {
    crate::types::ToolDefinition {
        name: "browser_search_images".into(),
        description: "Search configured image indexes and return bounded candidate metadata. Search does not download or open images. Each candidate includes an image URL and source URL for a later, separately approved download_image call.".into(),
        parameters: json!({
            "type":"object", "additionalProperties":false, "required":["query"],
            "properties":{"query":{"type":"string","maxLength":MAX_QUERY_BYTES},"count":{"type":"integer","minimum":1,"maximum":MAX_COUNT}}
        }),
    }
}

impl ToolRegistry {
    pub(super) async fn image_search(&self, args: ImageSearchArgs) -> Result<String, ToolError> {
        let query = args.query.trim();
        if query.is_empty() || query.len() > MAX_QUERY_BYTES {
            return Err(failure(
                "invalid_query",
                "query must contain 1 to 16384 UTF-8 bytes",
            ));
        }
        let endpoint = self.search_endpoint()?;
        if endpoint.backend != Backend::Searxng {
            return Err(failure(
                "unsupported_backend",
                "image search currently requires backend=searxng",
            ));
        }
        let count = args.count.unwrap_or(DEFAULT_COUNT).clamp(1, MAX_COUNT);
        self.require_network_read_approval(&format!(
            "search images using searxng at {} for: {query}",
            endpoint.url.origin().ascii_serialization()
        ))
        .await?;
        let bytes = transport::request(&endpoint, query, count, true, SEARCH_TIMEOUT).await?;
        format_image_results(&bytes, count)
    }
}

fn format_image_results(body: &[u8], count: usize) -> Result<String, ToolError> {
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| failure("malformed_response", "image search response is not JSON"))?;
    let items = value
        .get("images")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| failure("malformed_response", "image search response lacks images"))?;
    let mut results = Vec::new();
    for item in items.iter().take(count) {
        let object = item
            .as_object()
            .ok_or_else(|| failure("malformed_response", "image result is not an object"))?;
        let image_url = object
            .get("img_src")
            .or_else(|| object.get("image_url"))
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| failure("malformed_response", "image result lacks image URL"))?;
        let source_url = object
            .get("url")
            .or_else(|| object.get("source_url"))
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| failure("malformed_response", "image result lacks source URL"))?;
        let image_url = checked_image_url(image_url)?;
        let source_url = checked_image_url(source_url)?;
        let thumbnail_url = object
            .get("thumbnail_src")
            .or_else(|| object.get("thumbnail_url"))
            .and_then(serde_json::Value::as_str)
            .map(checked_image_url)
            .transpose()?;
        results.push(json!({
            "title": object.get("title").and_then(serde_json::Value::as_str).unwrap_or("").chars().take(400).collect::<String>(),
            "image_url": image_url,
            "source_url": source_url,
            "thumbnail_url": thumbnail_url,
            "mime": object.get("mime").and_then(serde_json::Value::as_str),
            "width": object.get("width").and_then(serde_json::Value::as_u64),
            "height": object.get("height").and_then(serde_json::Value::as_u64),
            "engine": object.get("engine").and_then(serde_json::Value::as_str),
        }));
    }
    Ok(json!({"backend":"searxng","returned_count":results.len(),"received_count":items.len(),"truncated":items.len()>count,"results":results}).to_string())
}

fn checked_image_url(raw: &str) -> Result<String, ToolError> {
    if raw.len() > 8192 || raw.chars().any(char::is_control) || raw.contains('\\') {
        return Err(failure("malformed_response", "image result URL is invalid"));
    }
    let url = reqwest::Url::parse(raw)
        .map_err(|_| failure("malformed_response", "image result URL is invalid"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || url
            .as_str()
            .split('/')
            .nth(2)
            .is_some_and(|authority| authority.contains('@'))
    {
        return Err(failure(
            "malformed_response",
            "image result URL must be credential-free HTTP(S)",
        ));
    }
    Ok(url.to_string())
}

fn parse_endpoint(base: &str, backend: Backend) -> Result<reqwest::Url, ToolError> {
    let mut url = reqwest::Url::parse(base.trim()).map_err(|_| {
        failure(
            "invalid_endpoint",
            "search endpoint must be an absolute HTTP(S) URL",
        )
    })?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url
            .as_str()
            .split('/')
            .nth(2)
            .is_some_and(|authority| authority.contains('@'))
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port_or_known_default() == Some(0)
    {
        return Err(failure(
            "invalid_endpoint",
            "search endpoint requires a host and cannot contain credentials, query or fragment",
        ));
    }
    match backend {
        Backend::SomeIm => url.set_path("/api/v1/customer/web-search"),
        Backend::Searxng => {
            let path = url.path().trim_end_matches('/');
            let path = if path.ends_with("/search") {
                path.to_owned()
            } else {
                format!("{path}/search")
            };
            url.set_path(&path);
        }
    }
    Ok(url)
}

fn failure(code: &str, message: &str) -> ToolError {
    ToolError::Network(format!("search[{code}]: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_debug_redacts_key_and_endpoint() {
        let settings = SearchSettings {
            backend: SearchBackend::Searxng,
            api_base: Some("https://fixture-user:fixture-secret@example.org/private".into()),
            api_key: Some("unit-fixture-key".into()),
            allow_private_endpoint: false,
        };
        let debug = format!("{settings:?}");
        assert!(!debug.contains("fixture-secret"));
        assert!(!debug.contains("unit-fixture-key"));
        assert!(!debug.contains("private\""));
    }

    #[test]
    fn legacy_someim_debug_redacts_key_and_endpoint() {
        let config = super::super::WebToolConfig {
            some_im_base_url: "https://fixture-user:p@example.org/private".into(),
            api_key: "synthetic-legacy-debug-key".into(),
        };
        let debug = format!("{config:?}");
        assert!(!debug.contains("synthetic-legacy-debug-key"));
        assert!(!debug.contains("fixture-user"));
    }

    #[test]
    fn endpoint_validation_is_syntactic_and_preserves_searxng_prefix() {
        let url = parse_endpoint("https://search.invalid/prefix/", Backend::Searxng).unwrap();
        assert_eq!(url.as_str(), "https://search.invalid/prefix/search");
        assert!(parse_endpoint("https://u:p@search.invalid", Backend::Searxng).is_err());
        assert!(parse_endpoint("https://search.invalid/?key=x", Backend::Searxng).is_err());
        assert!(parse_endpoint("https://search.invalid/#key", Backend::Searxng).is_err());
        let url = parse_endpoint("https://some.invalid/v1", Backend::SomeIm).unwrap();
        assert_eq!(url.path(), "/api/v1/customer/web-search");
    }

    #[test]
    fn image_results_are_bounded_and_reject_credentials() {
        let body = br#"{"images":[{"title":"star","img_src":"https://images.example/star.jpg","url":"https://source.example/page","thumbnail_src":"https://images.example/thumb.jpg","width":1200,"height":800}]}"#;
        let value: serde_json::Value =
            serde_json::from_str(&format_image_results(body, 8).unwrap()).unwrap();
        assert_eq!(value["returned_count"], 1);
        assert_eq!(
            value["results"][0]["image_url"],
            "https://images.example/star.jpg"
        );
        let bad = br#"{"images":[{"title":"x","img_src":"https://u:p@example.org/a.jpg","url":"https://source.example"}]}"#;
        assert!(format_image_results(bad, 8).is_err());
    }
}
