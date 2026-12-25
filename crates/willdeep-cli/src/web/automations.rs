//! Web only forwards interactive requests for local, registered workspaces.
use super::{
    WebError, WebState, desktop::DesktopAuthenticated, project_catalog::require_local_edit,
    registered_web_workspaces, schedules, select_workspace, shellexpand_home,
};
use axum::{
    Extension, Json, Router,
    extract::{
        Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::HeaderMap,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{collections::BTreeSet, path::Path, sync::Arc};
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<WebState>> {
    Router::new()
        .route("/api/automations", get(list).post(change))
        .route("/api/automations/overview", get(overview))
        .route("/api/automations/global", post(global_change))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    workspace: String,
}

#[derive(Deserialize)]
struct Change {
    workspace: String,
    action: String,
    request_id: Uuid,
    #[serde(flatten)]
    params: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum GlobalChange {
    AddProject {
        path: String,
        request_id: Uuid,
    },
    RemoveProject {
        workspace_id: Uuid,
        request_id: Uuid,
    },
    SaveGlobal {
        skills: Vec<String>,
        request_id: Uuid,
    },
}

fn require_local(
    writable: bool,
    headers: &HeaderMap,
    desktop_authenticated: bool,
) -> Result<(), WebError> {
    if headers
        .keys()
        .any(|name| name == "forwarded" || name.as_str().starts_with("x-forwarded-"))
    {
        return Err(WebError::forbidden(
            "Automations reject forwarded proxy requests",
        ));
    }
    if ["host", "origin", "sec-fetch-site"]
        .iter()
        .any(|&key| headers.get_all(key).iter().count() > 1)
    {
        return Err(WebError::forbidden(
            "Automations reject duplicate origin headers",
        ));
    }
    if desktop_authenticated {
        if !writable {
            return Err(WebError::forbidden(
                "Automations require a writable local listener",
            ));
        }
        return Ok(());
    }
    require_local_edit(writable, headers)
}

async fn list(
    State(state): State<Arc<WebState>>,
    desktop: Option<Extension<DesktopAuthenticated>>,
    headers: HeaderMap,
    query: Result<Query<List>, QueryRejection>,
) -> Result<Json<Value>, WebError> {
    require_local(state.settings_writable, &headers, desktop.is_some())?;
    let Query(query) = query.map_err(|_| WebError::bad_request("A workspace is required"))?;
    forward(&state, query.workspace, "automation.list", None, Map::new()).await
}

async fn enrich_overview(state: &WebState, mut payload: Value) -> Result<Json<Value>, WebError> {
    let tracked_paths: BTreeSet<String> = payload
        .get("projects")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("workspace")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    let registered = registered_web_workspaces(state).await?;
    let candidates = tokio::task::spawn_blocking(move || {
        registered
            .into_iter()
            .filter(|workspace| {
                let path_str = workspace.root.to_string_lossy();
                !tracked_paths.contains(path_str.as_ref()) && workspace.root.join(".git").exists()
            })
            .map(|workspace| {
                json!({
                    "id": workspace.id.to_string(),
                    "path": workspace.root.to_string_lossy(),
                    "name": workspace.name,
                })
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(|error| WebError::internal(error.to_string()))?;
    if let Some(object) = payload.as_object_mut() {
        object.insert("available_workspaces".into(), Value::Array(candidates));
    }
    Ok(Json(payload))
}

async fn overview(
    State(state): State<Arc<WebState>>,
    desktop: Option<Extension<DesktopAuthenticated>>,
    headers: HeaderMap,
) -> Result<Json<Value>, WebError> {
    require_local(state.settings_writable, &headers, desktop.is_some())?;
    let payload = schedules::call(&state, "automation.overview", json!({}), None).await?;
    enrich_overview(&state, payload).await
}

async fn global_change(
    State(state): State<Arc<WebState>>,
    desktop: Option<Extension<DesktopAuthenticated>>,
    headers: HeaderMap,
    body: Result<Json<GlobalChange>, JsonRejection>,
) -> Result<Json<Value>, WebError> {
    require_local(state.settings_writable, &headers, desktop.is_some())?;
    let Json(change) = body.map_err(|_| WebError::bad_request("Invalid automation request"))?;
    let payload = match change {
        GlobalChange::AddProject { path, request_id } => {
            if request_id.is_nil() {
                return Err(WebError::bad_request("Invalid request ID"));
            }
            let expanded = shellexpand_home(path.trim());
            if expanded.is_empty() || !Path::new(&expanded).is_absolute() {
                return Err(WebError::bad_request(
                    "An absolute local Git directory path is required",
                ));
            }
            schedules::call(
                &state,
                "automation.add_project",
                json!({ "path": expanded }),
                Some(request_id),
            )
            .await?
        }
        GlobalChange::RemoveProject {
            workspace_id,
            request_id,
        } => {
            if request_id.is_nil() || workspace_id.is_nil() {
                return Err(WebError::bad_request("Invalid request or workspace ID"));
            }
            schedules::call(
                &state,
                "automation.remove_project",
                json!({ "workspace_id": workspace_id.to_string() }),
                Some(request_id),
            )
            .await?
        }
        GlobalChange::SaveGlobal { skills, request_id } => {
            if request_id.is_nil() {
                return Err(WebError::bad_request("Invalid request ID"));
            }
            schedules::call(
                &state,
                "automation.save_global",
                json!({ "skills": skills }),
                Some(request_id),
            )
            .await?
        }
    };
    enrich_overview(&state, payload).await
}

impl Change {
    fn operation(&self) -> Result<String, WebError> {
        let operation = format!("automation.{}", self.action);
        if self.request_id.is_nil()
            || matches!(
                self.action.as_str(),
                "list" | "overview" | "add_project" | "remove_project" | "save_global"
            )
            || !crate::daemon::valid_automation_params(&operation, &self.params)
        {
            return Err(WebError::bad_request(
                "Invalid automation action or parameters",
            ));
        }
        Ok(operation)
    }
}

async fn change(
    State(state): State<Arc<WebState>>,
    desktop: Option<Extension<DesktopAuthenticated>>,
    headers: HeaderMap,
    body: Result<Json<Change>, JsonRejection>,
) -> Result<Json<Value>, WebError> {
    require_local(state.settings_writable, &headers, desktop.is_some())?;
    let Json(change) = body.map_err(|_| WebError::bad_request("Invalid automation request"))?;
    let operation = change.operation()?;
    forward(
        &state,
        change.workspace,
        &operation,
        Some(change.request_id),
        change.params,
    )
    .await
}

async fn forward(
    state: &WebState,
    workspace: String,
    operation: &str,
    request_id: Option<Uuid>,
    mut params: Map<String, Value>,
) -> Result<Json<Value>, WebError> {
    if !Path::new(&workspace).is_absolute() {
        return Err(WebError::bad_request("An absolute workspace is required"));
    }
    let registered = select_workspace(state, Some(&workspace)).await?;
    // Bind the current registration to the RPC, including when a directory is
    // removed and re-added at the same path before the daemon admits the call.
    params.insert(
        "workspace".into(),
        registered.root.to_string_lossy().into_owned().into(),
    );
    params.insert("workspace_id".into(), registered.id.to_string().into());
    schedules::call(state, operation, Value::Object(params), request_id)
        .await
        .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_local_same_origin_requests_are_eligible() {
        let mut headers = HeaderMap::new();
        headers.insert("host", "localhost:8123".parse().unwrap());
        headers.insert("origin", "http://localhost:8123".parse().unwrap());
        headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
        assert!(require_local(true, &headers, false).is_ok());
        assert!(require_local(false, &headers, false).is_err());
        for (name, value) in [
            ("origin", "null"),
            ("origin", "http://localhost:8124"),
            ("sec-fetch-site", "same-site"),
            ("host", "remote.example"),
            ("x-forwarded-for", "192.0.2.1"),
            ("forwarded", "for=192.0.2.1"),
        ] {
            let mut untrusted = headers.clone();
            untrusted.insert(name, value.parse().unwrap());
            assert!(require_local(true, &untrusted, false).is_err());
        }
        // Authenticated Desktop WebView requests (already verified by DesktopAccess
        // host/origin/cookie checks) remain allowed even if WebKit sends same-site.
        let mut desktop_same_site = headers.clone();
        desktop_same_site.insert("sec-fetch-site", "same-site".parse().unwrap());
        assert!(require_local(true, &desktop_same_site, true).is_ok());
        assert!(require_local(false, &desktop_same_site, true).is_err());
        desktop_same_site.insert("x-forwarded-for", "192.0.2.1".parse().unwrap());
        assert!(require_local(true, &desktop_same_site, true).is_err());

        headers.append("origin", "http://localhost:8123".parse().unwrap());
        assert!(require_local(true, &headers, false).is_err());
    }

    #[test]
    fn mutation_requires_request_identity_and_rejects_scheduler_or_workspace_overrides() {
        let id = Uuid::new_v4();
        let payload = json!({"workspace":"/project", "action":"scan", "request_id":id,
            "revision":4, "restart":false});
        let change: Change = serde_json::from_value(payload.clone()).unwrap();
        assert_eq!(change.operation().unwrap(), "automation.scan");
        assert_eq!(change.request_id, id);
        assert_eq!(
            Value::Object(change.params),
            json!({"revision":4,"restart":false})
        );
        for (key, value) in [
            ("scheduled", json!(false)),
            ("workspace_id", json!(id)),
            ("writable", json!(true)),
            ("action", json!("list")),
            ("action", json!("overview")),
            ("action", json!("add_project")),
            ("action", json!("remove_project")),
            ("action", json!("save_global")),
            ("request_id", json!(Uuid::nil())),
            ("restart", json!(1)),
        ] {
            let mut bad = payload.clone();
            bad[key] = value;
            assert!(
                serde_json::from_value::<Change>(bad)
                    .unwrap()
                    .operation()
                    .is_err()
            );
        }
        let mut missing = payload;
        missing.as_object_mut().unwrap().remove("request_id");
        assert!(serde_json::from_value::<Change>(missing).is_err());
    }
}
