use super::{WebError, WebState, WorkspaceSummary, registered_web_workspaces, shellexpand_home};
use crate::daemon::{
    RuntimeProject, SaveProject,
    project_api::{self, ProjectRpcError},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, header},
    routing::{get, put},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::PathBuf, sync::Arc};
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<WebState>> {
    Router::new()
        .route("/api/projects", get(list).post(prepare))
        .route("/api/projects/{id}", put(save))
}

#[derive(Serialize)]
struct Project {
    id: Uuid,
    name: String,
    revision: u64,
    folders: Vec<WorkspaceSummary>,
}

#[derive(Serialize)]
struct ProjectList {
    writable: bool,
    supported: bool,
    projects: Vec<Project>,
}

fn project_dto(project: RuntimeProject, allowed: &HashSet<Uuid>) -> Project {
    Project {
        id: project.id,
        name: project.name,
        revision: project.revision,
        folders: project
            .folders
            .into_iter()
            .filter(|folder| allowed.contains(&folder.id))
            .map(Into::into)
            .collect(),
    }
}

async fn list(State(state): State<Arc<WebState>>) -> Result<Json<ProjectList>, WebError> {
    let allowed = registered_web_workspaces(&state).await?;
    let (projects, supported) = match project_api::projects(&state.home).await {
        Ok(projects) => (projects, true),
        Err(ProjectRpcError::Unsupported) => (
            allowed
                .iter()
                .map(|folder| RuntimeProject {
                    id: folder.id,
                    name: folder.name.clone(),
                    revision: 0,
                    folders: vec![folder.clone()],
                })
                .collect(),
            false,
        ),
        Err(reason) => return Err(web_error(reason)),
    };
    let allowed = allowed.iter().map(|folder| folder.id).collect();
    Ok(Json(ProjectList {
        writable: supported && state.settings_writable,
        supported,
        projects: projects
            .into_iter()
            .map(|project| project_dto(project, &allowed))
            .filter(|project| !project.folders.is_empty())
            .collect(),
    }))
}

fn origin_matches_http_host(origin: &str, host: &str) -> bool {
    let Ok(origin_uri) = origin.parse::<axum::http::Uri>() else {
        return false;
    };
    if origin_uri.scheme_str() != Some("http") {
        return false;
    }
    if origin_uri
        .path_and_query()
        .is_some_and(|pq| pq.as_str() != "/")
    {
        return false;
    }
    let Some(origin_auth) = origin_uri.authority() else {
        return false;
    };
    let Ok(host_auth) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    origin_auth.host().eq_ignore_ascii_case(host_auth.host())
        && origin_auth.port_u16().unwrap_or(80) == host_auth.port_u16().unwrap_or(80)
}

pub(super) fn require_local_edit(writable: bool, headers: &HeaderMap) -> Result<(), WebError> {
    let allowed_host = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .filter(|host| {
            host.parse::<axum::http::uri::Authority>()
                .is_ok_and(|authority| {
                    let name = authority.host().trim_matches(['[', ']']);
                    name.eq_ignore_ascii_case("localhost")
                        || name
                            .parse::<std::net::IpAddr>()
                            .is_ok_and(|ip| ip.is_loopback())
                })
        });
    let same_origin = allowed_host.is_some_and(|host| {
        headers.get(header::ORIGIN).is_none_or(|origin| {
            origin
                .to_str()
                .is_ok_and(|value| origin_matches_http_host(value, host))
        })
    });
    let same_site = headers
        .get("sec-fetch-site")
        .is_none_or(|site| site == "same-origin" || site == "none");
    if !writable {
        return Err(WebError::forbidden(
            "local settings are read-only on this listener",
        ));
    }
    if !same_origin {
        return Err(WebError::forbidden(
            "request Host or Origin does not match the local loopback origin",
        ));
    }
    if !same_site {
        return Err(WebError::forbidden(
            "cross-site requests are not allowed for local editing",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrepareFolder {
    path: String,
}

async fn prepare(
    State(state): State<Arc<WebState>>,
    headers: HeaderMap,
    Json(request): Json<PrepareFolder>,
) -> Result<Json<serde_json::Value>, WebError> {
    require_local_edit(state.settings_writable, &headers)?;
    let path = PathBuf::from(shellexpand_home(request.path.trim()));
    let candidate = project_api::prepare_folder(&state.home, path)
        .await
        .map_err(web_error)?;
    Ok(Json(serde_json::json!({ "candidate": candidate })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    id: Uuid,
    change: SaveProject,
}

async fn save(
    State(state): State<Arc<WebState>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<SaveRequest>,
) -> Result<Json<serde_json::Value>, WebError> {
    require_local_edit(state.settings_writable, &headers)?;
    if request.id != id {
        return Err(WebError::bad_request("project ID does not match the path"));
    }
    let saved = project_api::save_project(&state.home, id, request.change)
        .await
        .map_err(web_error)?;
    // Local owners can see their saved configuration, including a folder that
    // may become inaccessible between commit and refresh.
    let dto = saved.map(|project| {
        let ids = project.folders.iter().map(|folder| folder.id).collect();
        project_dto(project, &ids)
    });
    Ok(Json(serde_json::json!({ "project": dto })))
}

pub(super) fn web_error(error: ProjectRpcError) -> WebError {
    match error {
        ProjectRpcError::Unsupported => {
            WebError::conflict("update WillDeep Runtime to edit projects")
        }
        ProjectRpcError::Rejected(message) => WebError::bad_request(message),
        ProjectRpcError::Conflict(message) => WebError::conflict(message),
        ProjectRpcError::NotFound(message) => WebError::not_found(message),
        ProjectRpcError::Unavailable(error) => WebError::from_anyhow(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_edits_only_accept_loopback_same_origin() {
        for (writable, host, origin, site, allowed) in [
            (
                true,
                "localhost:9847",
                "http://localhost:9847",
                "same-origin",
                true,
            ),
            (true, "[::1]:9847", "http://[::1]:9847", "same-origin", true),
            (
                true,
                "localhost:9847",
                "http://localhost:9848",
                "same-site",
                false,
            ),
            (
                true,
                "web.example.test",
                "http://web.example.test",
                "same-origin",
                false,
            ),
            (
                false,
                "localhost:9847",
                "http://localhost:9847",
                "same-origin",
                false,
            ),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, host.parse().unwrap());
            headers.insert(header::ORIGIN, origin.parse().unwrap());
            headers.insert("sec-fetch-site", site.parse().unwrap());
            assert_eq!(require_local_edit(writable, &headers).is_ok(), allowed);
        }
    }
}
