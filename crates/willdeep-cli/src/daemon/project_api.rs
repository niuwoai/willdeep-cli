//! Local Runtime boundary for the project catalog. No Web-only state authorizes a folder.
use super::{
    ensure_running, require_running, runtime_client,
    tui_bridge::RemoteRuntimeSession,
    workspace_store::project_catalog::{FolderCandidate, RuntimeProject, SaveProject},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::path::{Path, PathBuf};
use uuid::Uuid;
use willdeep_runtime_protocol::{ApiResponse, ErrorCode};

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProjectRpcError {
    #[error("this Runtime does not support project editing")]
    Unsupported,
    #[error("{0}")]
    Rejected(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    NotFound(String),
    #[error(transparent)]
    Unavailable(#[from] anyhow::Error),
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectMember {
    pub project_id: Uuid,
    pub workspace_id: Uuid,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrepareProjectFolder {
    pub path: PathBuf,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveRuntimeProject {
    pub id: Uuid,
    pub change: SaveProject,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateProjectSession {
    pub member: ProjectMember,
    pub id: Uuid,
    pub profile: Option<String>,
    pub model: Option<String>,
    pub config: Option<PathBuf>,
}

async fn call<R: DeserializeOwned>(
    home: &Path,
    operation: &str,
    params: &impl Serialize,
    write: bool,
) -> Result<R, ProjectRpcError> {
    let state = if write {
        ensure_running(home).await?
    } else {
        require_running(home).await?
    };
    let response = runtime_client(&state)?
        .call(operation, params, write.then(Uuid::new_v4))
        .await
        .map_err(anyhow::Error::from)?;
    match response {
        ApiResponse::Ok { data, .. } => Ok(data),
        ApiResponse::Error { error, .. } => Err(match error.code {
            ErrorCode::UnsupportedOperation => ProjectRpcError::Unsupported,
            ErrorCode::Conflict => ProjectRpcError::Conflict(error.message),
            ErrorCode::InvalidRequest | ErrorCode::Forbidden => {
                ProjectRpcError::Rejected(error.message)
            }
            ErrorCode::NotFound => ProjectRpcError::NotFound(error.message),
            _ => ProjectRpcError::Unavailable(anyhow::anyhow!(
                "Runtime project operation {operation}: {}",
                error.message
            )),
        }),
    }
}

pub(crate) async fn projects(home: &Path) -> Result<Vec<RuntimeProject>, ProjectRpcError> {
    call(home, "project.list", &(), false).await
}

pub(crate) async fn prepare_folder(
    home: &Path,
    path: PathBuf,
) -> Result<FolderCandidate, ProjectRpcError> {
    call(
        home,
        "project.prepare_folder",
        &PrepareProjectFolder { path },
        true,
    )
    .await
}

pub(crate) async fn save_project(
    home: &Path,
    id: Uuid,
    change: SaveProject,
) -> Result<Option<RuntimeProject>, ProjectRpcError> {
    call(
        home,
        "project.save",
        &SaveRuntimeProject { id, change },
        true,
    )
    .await
}

pub(crate) async fn member(
    home: &Path,
    member: ProjectMember,
) -> Result<super::RuntimeWorkspace, ProjectRpcError> {
    call(home, "project.member", &member, false).await
}

pub(crate) async fn create_session(
    home: &Path,
    member: ProjectMember,
    id: Uuid,
    profile: Option<String>,
    model: Option<String>,
    config: Option<PathBuf>,
) -> Result<RemoteRuntimeSession, ProjectRpcError> {
    let session: willdeep_runtime_protocol::RuntimeSession = call(
        home,
        "project.session_create",
        &CreateProjectSession {
            member,
            id,
            profile,
            model,
            config,
        },
        true,
    )
    .await?;
    Ok(RemoteRuntimeSession {
        id: session.id,
        root_agent_id: session.root_agent_id,
    })
}
