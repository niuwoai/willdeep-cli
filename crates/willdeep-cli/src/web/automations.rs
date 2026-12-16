//! Web only forwards interactive requests for local, registered workspaces.
use super::{WebError, WebState, project_catalog::require_local_edit, schedules, select_workspace};
use axum::{
    Json, Router,
    extract::{
        Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::HeaderMap,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{path::Path, sync::Arc};
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<WebState>> {
    Router::new().route("/api/automations", get(list).post(change))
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

fn require_local(writable: bool, headers: &HeaderMap) -> Result<(), WebError> {
    if headers
        .keys()
        .any(|name| name == "forwarded" || name.as_str().starts_with("x-forwarded-"))
        || ["host", "origin", "sec-fetch-site"]
            .iter()
            .any(|&key| headers.get_all(key).iter().count() > 1)
        || require_local_edit(writable, headers).is_err()
    {
        return Err(WebError::forbidden(
            "Automations require a local, same-origin Web request",
        ));
    }
    Ok(())
}

async fn list(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    query: Result<Query<List>, QueryRejection>,
) -> Result<Json<Value>, WebError> {
    require_local(state.settings_writable, &headers)?;
    let Query(query) = query.map_err(|_| WebError::bad_request("A workspace is required"))?;
    forward(&state, query.workspace, "automation.list", None, Map::new()).await
}

impl Change {
    fn operation(&self) -> Result<String, WebError> {
        let operation = format!("automation.{}", self.action);
        if self.request_id.is_nil()
            || self.action == "list"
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
    headers: HeaderMap,
    body: Result<Json<Change>, JsonRejection>,
) -> Result<Json<Value>, WebError> {
    require_local(state.settings_writable, &headers)?;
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
    params.insert("workspace".into(), workspace.into());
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
        assert!(require_local(true, &headers).is_ok());
        assert!(require_local(false, &headers).is_err());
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
            assert!(require_local(true, &untrusted).is_err());
        }
        headers.append("origin", "http://localhost:8123".parse().unwrap());
        assert!(require_local(true, &headers).is_err());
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
