//! Web HTTP endpoint exposing workspace Git verification recheck.

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceVerificationStatusRequest {
    #[serde(default)]
    pub(super) path: Option<String>,
}

pub(super) async fn recheck(
    State(state): State<Arc<WebState>>,
    Json(request): Json<WorkspaceVerificationStatusRequest>,
) -> Result<Json<serde_json::Value>, WebError> {
    let workspace = select_workspace(&state, request.path.as_deref()).await?;
    let payload = crate::daemon::remote_workspace_verification_status(&state.home, workspace.id)
        .await
        .map_err(WebError::from_anyhow)?;
    Ok(Json(payload))
}
