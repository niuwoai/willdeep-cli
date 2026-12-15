//! Local plugin management. Acquiring an archive never runs package code or
//! grants permissions. Only a completely validated package can be published.
mod archive;
mod github;
mod publish;

use axum::{
    Json,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use willdeep_core::plugin::{
    PluginPackage, PluginSource,
    package::{WEB_REVISIONS, web_revision},
};

use super::PluginWebState;

const MAX_ZIP_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn builtin_version(id: &str) -> Option<&'static str> {
    match id {
        crate::video_studio_plugin::ID => Some(crate::video_studio_plugin::VERSION),
        crate::favorites_plugin::ID => Some(crate::favorites_plugin::VERSION),
        _ => crate::builtin_plugins::PACKAGES
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.version),
    }
}

pub(super) fn is_override(package: &PluginPackage) -> bool {
    package.source == PluginSource::Shared
        && package
            .root
            .parent()
            .filter(|dir| dir.ends_with(WEB_REVISIONS))
            .and_then(|dir| dir.parent())
            .and_then(|dir| web_revision(dir).ok().flatten())
            .is_some_and(|(path, pinned)| pinned && path == package.root)
}

#[derive(Debug, Serialize)]
pub(super) struct Receipt {
    id: String,
    version: String,
    previous_version: Option<String>,
    action: &'static str,
    builtin: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct InstallError(&'static str);

const INTERNAL: InstallError = InstallError("internal");
const CONFLICT: InstallError = InstallError("conflict");
const INVALID: InstallError = InstallError("invalid_package");
const LARGE: InstallError = InstallError("too_large");

impl IntoResponse for InstallError {
    fn into_response(self) -> Response {
        let status = match self.0 {
            "forbidden" => StatusCode::FORBIDDEN,
            "conflict" | "downgrade" => StatusCode::CONFLICT,
            "internal" => StatusCode::INTERNAL_SERVER_ERROR,
            "too_large" => StatusCode::PAYLOAD_TOO_LARGE,
            "download_failed" => StatusCode::BAD_GATEWAY,
            "not_found" => StatusCode::NOT_FOUND,
            _ => StatusCode::BAD_REQUEST,
        };
        (status, Json(json!({"code":self.0,"error":self.0}))).into_response()
    }
}

fn authorize(state: &PluginWebState, headers: &HeaderMap) -> Result<(), InstallError> {
    if !state.local_management || !crate::credential_api::same_origin_loopback(headers, true) {
        return Err(InstallError("forbidden"));
    }
    Ok(())
}

fn check_type(headers: &HeaderMap, mime: &str) -> Result<(), InstallError> {
    let supplied = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .unwrap_or_default()
        .trim();
    if !mime.eq_ignore_ascii_case(supplied) {
        return Err(INVALID);
    }
    Ok(())
}

pub(super) async fn zip_upload(
    State(state): State<Arc<PluginWebState>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Receipt>, InstallError> {
    authorize(&state, &headers)?;
    check_type(&headers, "application/zip")?;
    let _guard = state.package_change.try_lock().map_err(|_| CONFLICT)?;
    // Bypass the generic 1 MiB JSON extractor only for this bounded stream.
    let data = to_bytes(body, MAX_ZIP_BYTES).await.map_err(|_| LARGE)?;
    install(&state, data).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitHubRequest {
    url: String,
}

pub(super) async fn github_install(
    State(state): State<Arc<PluginWebState>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Receipt>, InstallError> {
    authorize(&state, &headers)?;
    check_type(&headers, "application/json")?;
    let _guard = state.package_change.try_lock().map_err(|_| CONFLICT)?;
    let data = to_bytes(body, 8192).await.map_err(|_| LARGE)?;
    let invalid_url = InstallError("invalid_url");
    let req: GitHubRequest = serde_json::from_slice(&data).map_err(|_| invalid_url)?;
    if !github::valid_url(&req.url) {
        return Err(invalid_url);
    }
    let zip = github::download(&req.url).await.map_err(|error| {
        if error.to_string() == github::TOO_LARGE {
            LARGE
        } else {
            InstallError("download_failed")
        }
    })?;
    install(&state, zip.into()).await
}

async fn install(
    state: &PluginWebState,
    data: axum::body::Bytes,
) -> Result<Json<Receipt>, InstallError> {
    let host = state.host().await.map_err(|_| INTERNAL)?;
    let worker = host.clone();
    let receipt = tokio::task::spawn_blocking(move || publish::install(&worker, &data))
        .await
        .map_err(|_| INTERNAL)??;
    if receipt.action != "unchanged" {
        host.refresh_after_package_change(&receipt.id).await;
        state.publish_gateway().await;
    }
    Ok(Json(receipt))
}

pub(super) async fn remove(
    state: Arc<PluginWebState>,
    plugin: String,
    headers: HeaderMap,
) -> Result<Json<Value>, InstallError> {
    authorize(&state, &headers)?;
    let _guard = state.package_change.try_lock().map_err(|_| CONFLICT)?;
    let host = state.host().await.map_err(|_| INTERNAL)?;
    let worker = host.clone();
    let id = plugin.clone();
    let restored = tokio::task::spawn_blocking(move || publish::remove(&worker, &id))
        .await
        .map_err(|_| INTERNAL)??;
    if !restored {
        host.forget(&plugin).await.map_err(|_| INTERNAL)?;
    }
    host.refresh_after_package_change(&plugin).await;
    state.publish_gateway().await;
    Ok(Json(json!({"removed": true, "restored":restored})))
}

#[cfg(test)]
mod tests;
