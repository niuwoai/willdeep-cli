//! A host-only interaction, separate from ask_user, conversation events and
//! the durable interaction log. A caller can satisfy a request, never read it.
pub(crate) mod provider;
use std::path::Path;

use anyhow::{Result, ensure};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::credentials::{self, Pending};
use crate::daemon::credential_bridge;
use crate::plugin_capabilities::PluginAiHost;
use crate::plugin_web::PluginWebError;
use crate::web::WebState;
use std::sync::Arc;

#[derive(Clone, Serialize)]
pub(crate) struct Service {
    pub service: String,
    pub origin: String,
    pub configured: bool,
    pub inline: bool,
}

#[derive(Clone, Serialize)]
pub(crate) struct Status {
    pub persistent: bool,
    pub services: Vec<Service>,
    pub pending: Vec<Pending>,
}

// No Debug or Serialize. Never put an Action in an event, task, or log.
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Provide {
        id: Uuid,
        value: String,
        remember: bool,
    },
    Cancel {
        id: Uuid,
    },
    Save {
        service: String,
        origin: String,
        value: String,
    },
    Migrate {
        service: String,
        origin: String,
    },
    Delete {
        service: String,
        origin: String,
    },
}

pub(crate) fn origin(base: &str) -> Result<String> {
    provider_origin("", base)
}

pub(crate) fn provider_origin(service: &str, base: &str) -> Result<String> {
    let url = reqwest::Url::parse(base)?;
    ensure!(
        (url.scheme() == "https" || credentials::gateway_origin_allowed(service, &url))
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "credential requires a trusted HTTPS service"
    );
    Ok(url.origin().ascii_serialization())
}

// Use the configured adapters' own URL resolvers, not a destination supplied
// by a model, client, or plugin. A change of origin is a new credential.
fn services(config: &Path) -> Result<Vec<Service>> {
    let file = crate::config::LoadedConfig::load(Some(config))?.file;
    let env = crate::provider_settings::ProviderEnvironment::read();
    let mut entries = Vec::new();
    for (id, profile) in &file.providers {
        if id == crate::magpie_integration::PROFILE_ID
            || crate::local_provider_discovery::is_gateway_profile(profile)
            || id.is_empty()
            || id.len() > 96
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            continue;
        }
        let base = if id == "some-im" {
            env.base(None, Some(profile), Some(crate::ProviderArg::SomeIm), false)
        } else {
            env.profile_base(profile)
        };
        if let Ok(origin) = base.and_then(|base| provider_origin(id, &base)) {
            entries.push(Service {
                service: id.clone(),
                origin,
                configured: false,
                inline: profile.api_key.is_some(),
            });
        }
    }
    if !file.providers.contains_key("some-im") {
        entries.push(Service {
            service: "some-im".into(),
            origin: "https://some.im".into(),
            configured: false,
            inline: false,
        });
    }
    Ok(entries)
}

/// A saved key must never follow an API base override, even if a session
/// happens to reuse a profile name. Do not mutate the profile or environment.
pub(crate) async fn profile_key(
    home: &Path,
    service: &str,
    profile: &crate::config::ProviderProfile,
    base: &str,
) -> Result<credentials::Secret> {
    profile_key_for_turn(home, service, profile, base, false).await
}

pub(crate) async fn profile_key_for_turn(
    home: &Path,
    service: &str,
    profile: &crate::config::ProviderProfile,
    base: &str,
    interactive: bool,
) -> Result<credentials::Secret> {
    ensure!(
        service != crate::magpie_integration::PROFILE_ID,
        "integration credentials are managed separately"
    );
    let registered = crate::provider_settings::ProviderEnvironment::read().profile_base(profile)?;
    let target = provider_origin(service, base)?;
    ensure!(
        target == provider_origin(service, &registered)?,
        "credential target mismatch"
    );
    if interactive && profile.api_key_env.is_none() {
        return credentials::request(home, service, &target, "WillDeep · Chat / 主模型对话").await;
    }
    credentials::lookup(home, service, &target).await?
        .ok_or_else(|| anyhow::anyhow!("API key is required for {service}. Configure this service in Credentials or api_key_env."))
}

/// Only the host adapter can choose the destination and redeem a grant.
/// Background jobs use previously configured keys and never wait for input.
pub(crate) async fn adapter_key(
    host: &PluginAiHost<'_>,
    service: &str,
    base: &str,
    purpose: &str,
) -> Result<credentials::Secret, PluginWebError> {
    let unavailable = || PluginWebError::BadRequest("credentialUnavailable".to_owned());
    let origin = origin(base).map_err(|_| unavailable())?;
    if host.production_prompt
        || host.production_session.is_some()
        || (host.usage_context.is_some() && host.origin_session.is_none())
    {
        credentials::lookup(host.home, service, &origin)
            .await
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)
    } else {
        credentials::request(host.home, service, &origin, purpose)
            .await
            .map_err(|_| unavailable())
    }
}

/// Fail closed on a misconfigured service that echoes the authentication header
/// in a response field, URL or tool argument. Do not format the response.
pub(crate) fn reject_echo(value: &serde_json::Value, key: &str) -> Result<(), PluginWebError> {
    use serde_json::Value;
    let rejected = || PluginWebError::BadRequest("invalidResponse".to_owned());
    match value {
        Value::Object(fields) => {
            for (name, child) in fields {
                if name.contains(key) {
                    return Err(rejected());
                }
                reject_echo(child, key)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                reject_echo(item, key)?;
            }
        }
        Value::String(text) if text.contains(key) => return Err(rejected()),
        _ => {}
    }
    Ok(())
}

pub(crate) async fn pending(home: &Path) -> Vec<Pending> {
    let mut prompts = credentials::pending(home);
    if let Ok(remote) = credential_bridge::list(home).await {
        prompts.extend(remote);
    }
    prompts
}

pub(crate) async fn status(home: &Path, config_path: &Path) -> Result<Status> {
    let mut services = services(config_path)?;
    let mut persistent = credentials::CAN_REMEMBER;
    for item in &mut services {
        let Ok(configured) = credentials::configured(home, &item.service, &item.origin).await
        else {
            // Still show the configured destinations, but do not offer to
            // replace a value when the system cannot verify its existence.
            persistent = false;
            break;
        };
        item.configured = configured;
    }
    Ok(Status {
        persistent,
        services,
        pending: pending(home).await,
    })
}

pub(crate) async fn submit(home: &Path, config_path: &Path, action: Action) -> Result<()> {
    match action {
        Action::Provide {
            id,
            value,
            remember,
        } => {
            if credentials::has_pending(home, id) {
                credentials::provide(home, id, value, remember).await
            } else {
                let key = credentials::Secret::new(value)?;
                credential_bridge::resolve(home, id, Some(&key), remember).await
            }
        }
        Action::Cancel { id } => {
            if credentials::has_pending(home, id) {
                credentials::cancel(home, id)
            } else {
                credential_bridge::resolve(home, id, None, false).await
            }
        }
        Action::Save {
            service,
            origin,
            value,
        } => {
            let mut value = zeroize::Zeroizing::new(value);
            validate_target(config_path, &service, &origin)?;
            credentials::save(home, &service, &origin, std::mem::take(&mut *value)).await
        }
        Action::Migrate { service, origin } => {
            validate_target(config_path, &service, &origin)?;
            provider::migrate(home, config_path, &service, &origin).await
        }
        Action::Delete { service, origin } => {
            validate_target(config_path, &service, &origin)?;
            credentials::delete(home, &service, &origin).await
        }
    }
}

fn validate_target(config: &Path, service: &str, target: &str) -> Result<()> {
    ensure!(
        services(config)?
            .iter()
            .any(|s| s.service == service && s.origin == target),
        "unknown credential target"
    );
    Ok(())
}

pub(crate) fn routes() -> Router<Arc<WebState>> {
    Router::new().route("/api/credentials", get(handle).post(handle))
}

// The ordinary Web listener has no authentication. Only accept same-origin
// requests on a loopback-only listener. Desktop also checks its private cookie.
pub(crate) fn local_request(headers: &HeaderMap, write: bool) -> bool {
    single_header(headers, "x-willdeep-credentials") == Some("1")
        && same_origin_loopback(headers, write)
}

fn single_header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut values = headers.get_all(key).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

pub(crate) fn same_origin_loopback(headers: &HeaderMap, write: bool) -> bool {
    if ["host", "origin", "sec-fetch-site", "x-willdeep-credentials"]
        .iter()
        .any(|key| headers.get_all(*key).iter().count() > 1)
    {
        return false;
    }
    let Some(host) = single_header(headers, "host") else {
        return false;
    };
    let Ok(authority) = host.parse::<http::uri::Authority>() else {
        return false;
    };
    let local = matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]");
    let expected = format!("http://{host}");
    let sec_fetch_site = single_header(headers, "sec-fetch-site");
    let has_credential_header = single_header(headers, "x-willdeep-credentials") == Some("1");
    local
        && !host.contains('@')
        && sec_fetch_site.is_none_or(|s| s == "same-origin")
        && match single_header(headers, "origin") {
            Some(origin) => {
                origin == expected
                    // macOS WebKit sends `Origin: null` for `mode: "same-origin"`
                    // requests when the page or fetch uses `Referrer-Policy: no-referrer`.
                    // Only allow it when paired with both the custom credential header
                    // and `Sec-Fetch-Site: same-origin` (sandboxed/opaque cross-site
                    // frames send `Sec-Fetch-Site: cross-site`).
                    || (origin == "null"
                        && has_credential_header
                        && sec_fetch_site == Some("same-origin"))
            }
            None => !write,
        }
}

async fn handle(State(state): State<Arc<WebState>>, request: Request) -> Response {
    let response = respond(&state, request)
        .await
        .unwrap_or_else(IntoResponse::into_response);
    let mut response = response;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        http::HeaderValue::from_static("no-store"),
    );
    response
}

async fn respond(state: &WebState, request: Request) -> Result<Response, StatusCode> {
    let write = request.method() == Method::POST;
    if !state.settings_writable || !local_request(request.headers(), write) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !write {
        if request.uri().query() == Some("pending=1") {
            return Ok(Json(serde_json::json!({
                "pending": pending(&state.home).await, "persistent": credentials::CAN_REMEMBER
            }))
            .into_response());
        }
        return Ok(Json(
            status(&state.home, &state.config_path)
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        )
        .into_response());
    }
    if request.uri().query().is_some()
        || request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            != Some("application/json")
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    // Do not use the default JSON rejection response: invalid values can
    // otherwise be included in the parser's error text.
    let bytes = axum::body::to_bytes(request.into_body(), 16 * 1024)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let action = serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
    let _guard = if matches!(
        &action,
        Action::Migrate { .. } | Action::Save { .. } | Action::Delete { .. }
    ) {
        Some(state.settings_write_lock.lock().await)
    } else {
        None
    };
    submit(&state.home, &state.config_path, action)
        .await
        .map_err(|_| StatusCode::CONFLICT)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests;
