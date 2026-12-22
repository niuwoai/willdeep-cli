//! Read-only Runtime control API endpoint for workspace Git verification status.

use super::*;

pub(super) async fn workspace_verification_status(
    state: &ServerState,
    request: &ApiRequest,
) -> ApiResult {
    let params = params::<IdParams>(request)?;
    let workspace = state
        .workspaces
        .list()
        .map_err(ApiFailure::internal)?
        .into_iter()
        .find(|workspace| workspace.id == params.id)
        .ok_or_else(|| ApiFailure::not_found("Runtime Workspace not found"))?;
    let root = workspace.root.clone();
    let verification_state = tokio::task::spawn_blocking(move || {
        super::super::diff_review::inspect_verification_state(&root)
    })
    .await
    .map_err(|error| {
        ApiFailure::internal(anyhow::anyhow!("verification probe panicked: {error}"))
    })?;
    json(serde_json::json!({
        "workspace_id": workspace.id,
        "verification_state": verification_state,
        "status": verification_state.status_str(),
        "can_read": verification_state.can_read(),
        "can_write": verification_state.can_write(),
        "can_verify": verification_state.can_verify(),
        "summary": verification_state.compact_summary(),
        "issues": verification_state.issues(),
        "total_issues": verification_state.total_issues(),
    }))
}
