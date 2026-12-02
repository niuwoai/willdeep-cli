//! Sidebar project placement is independent of the session's execution workspace.
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use axum::Json;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use fs2::FileExt;
use serde::Deserialize;

use super::{
    SessionStore, WebError, WebState, registered_web_workspaces, session_workspace_allowed,
};

const FILE_NAME: &str = "session-project-groups.json";
type Groups = HashMap<uuid::Uuid, PathBuf>;

pub(super) fn load(home: &Path) -> Result<Groups> {
    let path = home.join(FILE_NAME);
    let content = match std::fs::read(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Groups::new()),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    serde_json::from_slice(&content).with_context(|| format!("parse {}", path.display()))
}

fn store(home: &Path, groups: &Groups) -> Result<()> {
    std::fs::create_dir_all(home).with_context(|| format!("create {}", home.display()))?;
    let path = home.join(FILE_NAME);
    let temp = home.join(format!(".{FILE_NAME}.{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&temp, serde_json::to_vec(groups)?)
        .with_context(|| format!("write {}", temp.display()))?;
    if let Err(error) = std::fs::rename(&temp, &path) {
        let _ = std::fs::remove_file(&temp);
        return Err(error).with_context(|| format!("replace {}", path.display()));
    }
    Ok(())
}

fn update(home: &Path, id: uuid::Uuid, source: &Path, target: &Path) -> Result<()> {
    std::fs::create_dir_all(home).with_context(|| format!("create {}", home.display()))?;
    let lock_path = home.join("session-project-groups.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    lock.lock_exclusive()
        .with_context(|| format!("lock {}", lock_path.display()))?;
    let mut groups = load(home)?;
    if source == target {
        groups.remove(&id);
    } else {
        groups.insert(id, target.to_path_buf());
    }
    store(home, &groups)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectGroupRequest {
    workspace: String,
}

pub(super) async fn move_to_project(
    State(state): State<std::sync::Arc<WebState>>,
    UrlPath(id): UrlPath<uuid::Uuid>,
    Json(request): Json<ProjectGroupRequest>,
) -> Result<StatusCode, WebError> {
    let session = SessionStore::new(&state.home)
        .load(id)
        .map_err(|_| WebError::not_found("session was not found"))?;
    if !session_workspace_allowed(&state, &session).await? {
        return Err(WebError::forbidden(
            "session workspace is not in the server allowlist",
        ));
    }
    let available = registered_web_workspaces(&state).await?;
    let target = available
        .iter()
        .find(|workspace| workspace.root.to_string_lossy() == request.workspace)
        .ok_or_else(|| WebError::bad_request("target project is not in the server allowlist"))?;
    // The source workspace remains the execution and access-control boundary.
    let (home, source, destination) = (state.home.clone(), session.workspace, target.root.clone());
    tokio::task::spawn_blocking(move || update(&home, id, &source, &destination))
        .await
        .map_err(|error| WebError::internal(format!("saving session project group: {error}")))?
        .map_err(WebError::from_anyhow)?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_project_moves_preserve_each_record() {
        let home =
            std::env::temp_dir().join(format!("willdeep-project-groups-{}", uuid::Uuid::new_v4()));
        let ids = (0..12).map(|_| uuid::Uuid::new_v4()).collect::<Vec<_>>();
        let threads = ids
            .iter()
            .map(|id| {
                let (home, id) = (home.clone(), *id);
                std::thread::spawn(move || {
                    update(&home, id, Path::new("/source"), Path::new("/target"))
                })
            })
            .collect::<Vec<_>>();
        for thread in threads {
            thread.join().unwrap().unwrap();
        }
        assert_eq!(load(&home).unwrap().len(), ids.len());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn stores_and_reloads_project_placements() {
        let home =
            std::env::temp_dir().join(format!("willdeep-project-groups-{}", uuid::Uuid::new_v4()));
        let id = uuid::Uuid::new_v4();
        let mut groups = Groups::new();
        groups.insert(id, PathBuf::from("/other/project"));
        store(&home, &groups).unwrap();
        assert_eq!(load(&home).unwrap(), groups);
        groups.remove(&id);
        store(&home, &groups).unwrap();
        assert!(load(&home).unwrap().is_empty());
        std::fs::remove_dir_all(home).unwrap();
    }
}
