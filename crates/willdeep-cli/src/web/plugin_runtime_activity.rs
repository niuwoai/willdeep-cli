//! The bundled page's read-only view. The iframe supplies neither a scope nor a
//! runtime object ID. The browser host supplies its current workspace and session.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use willdeep_core::plugin::{HostError, PluginHost, PluginPermission, PluginSource};
use willdeep_core::{Session, SessionStore};
use willdeep_runtime_protocol::agent_team::{
    AgentRun, AgentRunReason, AgentTeamSummary, AgentUsageSummary,
};
use willdeep_runtime_protocol::workflow::{WorkflowNodeStatus, WorkflowRun, WorkflowRunStatus};
use willdeep_runtime_protocol::{AgentRetryWait, AgentStatus, ArtifactKind, ToolStatus};

use super::attention::{self, AttentionStatus, safe_label};
use super::{
    WebError, WebState, read_runtime_events, registered_web_workspaces,
    select_registered_workspace, web_kernel_event, web_runtime_agent, web_runtime_task,
};
use crate::builtin_plugins::runtime_activity_package::{PACKAGE, has_bundled_page};
use crate::daemon::tui_bridge::{RuntimeSnapshot, remote_agent_runs, remote_agent_team};
use crate::plugin_web::PluginWebState;

const ROW_LIMIT: usize = 30;

pub(super) fn routes(state: Arc<WebState>, plugins: Arc<PluginWebState>) -> Router {
    Router::new()
        .route("/api/plugins/{plugin}/runtime-activity", post(read))
        .route(
            "/api/plugins/{plugin}/runtime-activity/agent-runs",
            post(read_agent_runs),
        )
        .route(
            "/api/plugins/{plugin}/runtime-activity/workflows",
            post(read_workflows),
        )
        .route(
            "/api/plugins/{plugin}/runtime-activity/approvals/{id}/resolve",
            post(resolve_approval),
        )
        .with_state(state)
        .layer(Extension(plugins))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    /// Optional: the cross-project list must render even when no project is
    /// selected. A supplied value is still checked against the allowlist.
    workspace: Option<String>,
    session: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalAction {
    decision: ApprovalDecision,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ApprovalDecision {
    AllowOnce,
    Deny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentRunsScope {
    workspace: String,
    session: Uuid,
    agent_id: Uuid,
    #[serde(default)]
    after_sequence: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowScope {
    workspace: String,
    session: Uuid,
}

#[derive(Serialize)]
struct Activity {
    attention: Rows<AttentionRow>,
    session: Option<SessionActivity>,
}

#[derive(Serialize)]
struct Rows<T> {
    total: usize,
    items: Vec<T>,
}

impl<T> Rows<T> {
    fn from_items(items: impl Iterator<Item = T>) -> Self {
        let mut items = items;
        let first = items.by_ref().take(ROW_LIMIT).collect::<Vec<_>>();
        Self {
            total: first.len() + items.count(),
            items: first,
        }
    }
}

#[derive(Serialize)]
struct AttentionRow {
    /// Registered project root, used by the host to name and route the item.
    workspace: String,
    project: String,
    session_id: Uuid,
    active_turn_id: Option<Uuid>,
    title: Option<String>,
    /// Kept for older pages; `reasons` carries the same statuses with detail.
    statuses: Vec<AttentionStatus>,
    reasons: Vec<AttentionReasonRow>,
    /// Waiting approvals the page may resolve in place. Empty when the Session
    /// is only waiting for an answer or a failure is being reported.
    approvals: Vec<ApprovalRow>,
}

#[derive(Serialize)]
struct ApprovalRow {
    id: Uuid,
    title: String,
    summary: String,
}

#[derive(Serialize)]
struct AttentionReasonRow {
    status: AttentionStatus,
    failure_domain: Option<&'static str>,
    exit_code: Option<i32>,
}

#[derive(Serialize)]
struct SessionActivity {
    tasks: Rows<TaskRow>,
    agents: Rows<AgentRow>,
    tools: Rows<ToolRow>,
    artifacts: Rows<ArtifactRow>,
    events: Rows<EventRow>,
    teams: Rows<TeamRow>,
    team_statistics_unavailable: bool,
}

#[derive(Serialize)]
struct TaskRow {
    id: Uuid,
    status: &'static str,
    elapsed_seconds: u64,
    profile: Option<String>,
    exit_code: Option<i32>,
    failure_domain: Option<&'static str>,
}

#[derive(Serialize)]
struct AgentRow {
    id: Uuid,
    parent_id: Option<Uuid>,
    name: Option<String>,
    status: &'static str,
    profile: Option<String>,
    model: Option<String>,
    current_turn: u64,
    current_tool: Option<String>,
    retry_wait: Option<AgentRetryWait>,
    background: bool,
    dedicated_worktree: bool,
    worktree_branch: Option<String>,
    total_tokens: Option<u64>,
    elapsed_seconds: u64,
    workers: usize,
}

#[derive(Serialize)]
struct ToolRow {
    name: String,
    status: ToolStatus,
    started_at_ms: u64,
    duration_ms: Option<u64>,
}

#[derive(Serialize)]
struct ArtifactRow {
    title: String,
    kind: ArtifactKind,
    item_count: usize,
    created_at: u64,
}

#[derive(Serialize)]
struct EventRow {
    id: Uuid,
    source: String,
    kind: String,
    priority: String,
    title: Option<String>,
    requires_user_action: bool,
    merge_count: u32,
    created_at: String,
    delivery_state: String,
}

#[derive(Serialize)]
struct TeamRow {
    parent_session_id: Uuid,
    family_session_id: Option<Uuid>,
    policy: Option<TeamPolicyRow>,
    running: usize,
    queued: usize,
    completed_runs: usize,
    workers: Rows<TeamWorkerRow>,
    usage: UsageRow,
    parent_usage: UsageRow,
    child_usage: UsageRow,
    auxiliary_usage: UsageRow,
    compression_usage: UsageRow,
    family_usage: UsageRow,
    ledger_incomplete: bool,
}

#[derive(Serialize)]
struct TeamPolicyRow {
    max_concurrent: usize,
    max_queued: usize,
    token_budget: Option<u64>,
}

#[derive(Serialize)]
struct TeamWorkerRow {
    agent_id: Uuid,
    run_count: usize,
    queue_position: Option<usize>,
    latest_run: AgentRunRow,
    cumulative_usage: UsageRow,
}

#[derive(Serialize)]
struct AgentRunRow {
    id: Uuid,
    sequence: u64,
    reason: AgentRunReason,
    status: AgentStatus,
    label: String,
    model: Option<String>,
    queued_at_ms: u64,
    started_at_ms: Option<u64>,
    finished_at_ms: Option<u64>,
    current_turn: u64,
    current_tool: Option<String>,
    usage: UsageRow,
    delivered: bool,
}

#[derive(Serialize, Default)]
struct UsageRow {
    uncertain_execution: bool,
    model_calls: u64,
    unknown_usage_calls: u64,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
    total_tokens: Option<u64>,
    accounted_tokens: u64,
}

impl UsageRow {
    fn from_summary(usage: &AgentUsageSummary) -> Self {
        Self {
            uncertain_execution: usage.uncertain_execution,
            model_calls: usage.model_calls,
            unknown_usage_calls: usage.unknown_usage_calls,
            input_tokens: usage.input_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            output_tokens: usage.output_tokens,
            total_tokens: usage.total_tokens,
            accounted_tokens: usage.accounted_tokens,
        }
    }
}

#[derive(Serialize)]
struct AgentRuns {
    runs: Vec<AgentRunRow>,
    next_after_sequence: Option<u64>,
}

#[derive(Serialize)]
struct WorkflowRuns {
    runs: Rows<WorkflowRunRow>,
}

#[derive(Serialize)]
struct WorkflowRunRow {
    id: Uuid,
    revision: u64,
    definition_id: String,
    status: WorkflowRunStatus,
    created_at_ms: u64,
    finished_at_ms: Option<u64>,
    node_total: usize,
    nodes_completed: usize,
    nodes_failed: usize,
    nodes_cancelled: usize,
    nodes_running: usize,
    nodes_pending: usize,
    acknowledged: bool,
    source_run_id: Option<Uuid>,
    usage: UsageRow,
}

async fn read(
    State(state): State<Arc<WebState>>,
    Extension(plugins): Extension<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(scope): Json<Scope>,
) -> Result<Json<Activity>, WebError> {
    ensure_plugin(&plugin)?;
    let host = authorized_host(&plugins).await?;

    let allowed = registered_web_workspaces(&state).await?;
    let project = match scope.workspace.as_deref() {
        Some(value) => Some(select_registered_workspace(allowed.clone(), Some(value))?.root),
        None => None,
    };
    let details = async {
        let Some(id) = scope.session else {
            return Ok(None);
        };
        let workspace = match &project {
            Some(project) => resolve_session_workspace(&state.home, allowed, project, id).await?,
            None => resolve_session_workspace_anywhere(&state.home, allowed, id).await?,
        };
        let snapshot =
            crate::daemon::runtime_snapshot(&state.home, &workspace, Some(id), crate::Surface::Web)
                .await
                .map_err(WebError::from_anyhow)?;
        if snapshot.runtime_diagnostic.is_some() {
            return Err(WebError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: "runtimeActivityUnavailable".to_owned(),
            });
        }
        let root_agents = session_root_agents(&snapshot, id);
        let mut activity = project_session(snapshot, id);
        let home = state.home.clone();
        let events = tokio::task::spawn_blocking(move || read_runtime_events(&home, id))
            .await
            .map_err(|_| WebError::internal("runtimeActivityUnavailable"))??;
        activity.events = Rows::from_items(
            events
                .iter()
                .filter(|event| event.session_id == id && event.audience.user)
                .map(web_kernel_event)
                .map(|event| EventRow {
                    id: event.id,
                    source: safe_label(&event.source),
                    kind: safe_label(&event.kind),
                    priority: safe_label(&event.priority),
                    title: event.title_excerpt.map(|title| safe_label(&title)),
                    requires_user_action: event.requires_user_action,
                    merge_count: event.merge_count,
                    created_at: safe_label(&event.created_at),
                    delivery_state: safe_label(&event.delivery_state),
                }),
        );
        let (teams, unavailable) = project_teams(&state.home, root_agents).await;
        activity.teams = Rows::from_items(teams.into_iter());
        activity.team_statistics_unavailable = unavailable;
        Ok(Some(activity))
    };
    let (attention, session) = tokio::try_join!(
        attention::attention_sessions_across_workspaces(&state),
        details
    )?;
    // Recheck before publishing, including a concurrent disable or package change.
    authorize_request(host).await?;
    Ok(Json(Activity {
        attention: project_attention(attention),
        session,
    }))
}

async fn read_agent_runs(
    State(state): State<Arc<WebState>>,
    Extension(plugins): Extension<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(scope): Json<AgentRunsScope>,
) -> Result<Json<AgentRuns>, WebError> {
    ensure_plugin(&plugin)?;
    let host = authorized_host(&plugins).await?;
    let allowed = registered_web_workspaces(&state).await?;
    let project = select_registered_workspace(allowed.clone(), Some(&scope.workspace))?.root;
    let workspace =
        resolve_session_workspace(&state.home, allowed, &project, scope.session).await?;
    let snapshot = crate::daemon::runtime_snapshot(
        &state.home,
        &workspace,
        Some(scope.session),
        crate::Surface::Web,
    )
    .await
    .map_err(WebError::from_anyhow)?;
    if snapshot.runtime_diagnostic.is_some() {
        return Err(WebError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "runtimeActivityUnavailable".to_owned(),
        });
    }
    if !session_agent_ids(&snapshot, scope.session).contains(&scope.agent_id) {
        return Err(WebError::forbidden("runtimeActivityScopeDenied"));
    }
    let page = remote_agent_runs(&state.home, scope.agent_id, scope.after_sequence)
        .await
        .map_err(|error| {
            warn_failure("runtime_activity_agent_runs_failed", &error);
            WebError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: "runtimeActivityUnavailable".to_owned(),
            }
        })?;
    authorize_request(host).await?;
    Ok(Json(AgentRuns {
        // The Runtime returns the whole session's history when asked for the
        // root Agent; the card is about this Agent, so keep only its runs.
        runs: project_agent_runs(page.runs, scope.agent_id),
        next_after_sequence: page.next_after_sequence,
    }))
}

async fn read_workflows(
    State(state): State<Arc<WebState>>,
    Extension(plugins): Extension<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(scope): Json<WorkflowScope>,
) -> Result<Json<WorkflowRuns>, WebError> {
    ensure_plugin(&plugin)?;
    let host = authorized_host(&plugins).await?;
    let allowed = registered_web_workspaces(&state).await?;
    let project = select_registered_workspace(allowed.clone(), Some(&scope.workspace))?.root;
    let _ = resolve_session_workspace(&state.home, allowed, &project, scope.session).await?;
    let home = state.home.clone();
    let session = scope.session;
    let runs = tokio::task::spawn_blocking(move || {
        willdeep_core::workflow::WorkflowStore::new(&home, session).list_runs()
    })
    .await
    .map_err(|_| WebError::internal("runtimeActivityUnavailable"))?
    .map_err(|error| {
        warn_failure("runtime_activity_workflow_history_failed", &error);
        WebError::internal("runtimeActivityUnavailable")
    })?;
    authorize_request(host).await?;
    Ok(Json(WorkflowRuns {
        runs: Rows::from_items(runs.into_iter().map(project_workflow_run)),
    }))
}

/// Resolve one approval that the page has already displayed. The page supplies
/// only a gate id and a decision; the Workspace and Session are reverse-mapped
/// from the Runtime snapshot and re-checked against the registered list.
async fn resolve_approval(
    State(state): State<Arc<WebState>>,
    Extension(plugins): Extension<Arc<PluginWebState>>,
    Path((plugin, id)): Path<(String, Uuid)>,
    Json(action): Json<ApprovalAction>,
) -> Result<StatusCode, WebError> {
    ensure_plugin(&plugin)?;
    let host = authorized_host_for(&plugins, PluginPermission::RuntimeActivityControl).await?;

    let snapshot = crate::daemon::tui_bridge::remote_attention_snapshot(&state.home)
        .await
        .map_err(|error| {
            warn_failure("runtime_activity_approval_snapshot_failed", &error);
            WebError::internal("runtimeActivityUnavailable")
        })?;
    let Some(session) = attention::approval_owner(&snapshot, id) else {
        return Err(WebError::not_found("runtimeActivityGateGone"));
    };

    let allowed = registered_web_workspaces(&state).await?;
    let allowed_roots = allowed
        .iter()
        .map(|workspace| workspace.root.clone())
        .collect::<Vec<_>>();
    let home = state.home.clone();
    let (exists, registered) = tokio::task::spawn_blocking(move || {
        let digests = SessionStore::new(&home).digests();
        let targets = crate::daemon::child_session_target_roots(&home)
            .map_err(|_| WebError::internal("runtimeActivityUnavailable"))?;
        Ok::<_, WebError>((
            digests.iter().any(|digest| digest.id == session),
            attention::session_project_root(&digests, &allowed_roots, &targets, session),
        ))
    })
    .await
    .map_err(|_| WebError::internal("runtimeActivityUnavailable"))??;
    if !exists {
        return Err(WebError::not_found("runtimeActivityGateGone"));
    }
    if registered.is_none() {
        return Err(WebError::forbidden("runtimeActivityScopeDenied"));
    }

    // Re-check immediately before the side effect: a concurrent disable, package
    // change, or permission revocation must win over a stale page.
    authorize_request_for(host, PluginPermission::RuntimeActivityControl).await?;
    let decision = match action.decision {
        ApprovalDecision::AllowOnce => willdeep_core::ApprovalDecision::AllowOnce,
        ApprovalDecision::Deny => willdeep_core::ApprovalDecision::Deny,
    };
    crate::daemon::resolve_remote_approval(&state.home, id, decision)
        .await
        .map_err(|error| {
            warn_failure("runtime_activity_approval_resolve_failed", &error);
            WebError::internal("runtimeActivityUnavailable")
        })?;
    Ok(StatusCode::NO_CONTENT)
}

fn ensure_plugin(plugin: &str) -> Result<(), WebError> {
    if plugin == PACKAGE.id {
        Ok(())
    } else {
        Err(WebError::forbidden("runtimeActivityDenied"))
    }
}

async fn authorized_host(plugins: &PluginWebState) -> Result<Arc<PluginHost>, WebError> {
    authorized_host_for(plugins, PluginPermission::RuntimeActivityRead).await
}

async fn authorized_host_for(
    plugins: &PluginWebState,
    permission: PluginPermission,
) -> Result<Arc<PluginHost>, WebError> {
    let host = plugins.host().await.map_err(|error| {
        eprintln!("warning: runtime_activity_plugin_host_failed error={error}");
        WebError::internal("runtimeActivityUnavailable")
    })?;
    authorize_request_for(host.clone(), permission).await?;
    Ok(host)
}

async fn authorize_request(host: Arc<PluginHost>) -> Result<(), WebError> {
    authorize_request_for(host, PluginPermission::RuntimeActivityRead).await
}

async fn authorize_request_for(
    host: Arc<PluginHost>,
    permission: PluginPermission,
) -> Result<(), WebError> {
    tokio::task::spawn_blocking(move || authorize_for(&host, permission))
        .await
        .map_err(|_| WebError::internal("runtimeActivityUnavailable"))?
}

#[cfg(test)]
fn authorize(host: &PluginHost) -> Result<(), WebError> {
    authorize_for(host, PluginPermission::RuntimeActivityRead)
}

fn authorize_for(host: &PluginHost, permission: PluginPermission) -> Result<(), WebError> {
    let denied = || WebError::forbidden("runtimeActivityDenied");
    let package = host
        .permitted_package(PACKAGE.id, permission)
        .map_err(|error| match error {
            HostError::UnknownPlugin(_)
            | HostError::NotEnabled(_)
            | HostError::PluginChanged(_)
            | HostError::PermissionDenied { .. } => denied(),
            error => {
                eprintln!("warning: runtime_activity_authorization_failed error={error}");
                WebError::internal("runtimeActivityUnavailable")
            }
        })?;
    if package.source != PluginSource::Shared
        || package.version != PACKAGE.version
        || !has_bundled_page(&package)
    {
        return Err(denied());
    }
    Ok(())
}

async fn resolve_session_workspace(
    home: &FsPath,
    allowed: Vec<crate::daemon::RuntimeWorkspace>,
    project: &FsPath,
    id: Uuid,
) -> Result<PathBuf, WebError> {
    let home = home.to_path_buf();
    let allowed = allowed
        .into_iter()
        .map(|workspace| workspace.root)
        .collect::<HashSet<_>>();
    let project = project.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let targets = crate::daemon::child_session_target_roots(&home)
            .map_err(|_| WebError::internal("runtimeActivityUnavailable"))?;
        session_workspace(&SessionStore::new(&home), &allowed, &targets, &project, id)
    })
    .await
    .map_err(|_| WebError::internal("runtimeActivityUnavailable"))?
}

async fn resolve_session_workspace_anywhere(
    home: &FsPath,
    allowed: Vec<crate::daemon::RuntimeWorkspace>,
    id: Uuid,
) -> Result<PathBuf, WebError> {
    let home = home.to_path_buf();
    let allowed = allowed
        .into_iter()
        .map(|workspace| workspace.root)
        .collect::<HashSet<_>>();
    tokio::task::spawn_blocking(move || {
        let targets = crate::daemon::child_session_target_roots(&home)
            .map_err(|_| WebError::internal("runtimeActivityUnavailable"))?;
        session_any_workspace(&SessionStore::new(&home), &allowed, &targets, id)
    })
    .await
    .map_err(|_| WebError::internal("runtimeActivityUnavailable"))?
}

fn session_any_workspace(
    store: &SessionStore,
    allowed: &HashSet<PathBuf>,
    targets: &HashMap<Uuid, PathBuf>,
    id: Uuid,
) -> Result<PathBuf, WebError> {
    let denied = || WebError::forbidden("runtimeActivityScopeDenied");
    let session = store.load(id).map_err(|_| denied())?;
    if let Some(target) = targets.get(&id) {
        return allowed
            .contains(target)
            .then(|| target.clone())
            .ok_or_else(denied);
    }
    if allowed.contains(&session.workspace) {
        return Ok(session.workspace);
    }
    if let Some(parent) = session.parent_session_id.and_then(|id| store.load(id).ok())
        && allowed.contains(&parent.workspace)
    {
        return Ok(session.workspace);
    }
    Err(denied())
}

fn session_workspace(
    store: &SessionStore,
    allowed: &HashSet<PathBuf>,
    targets: &HashMap<Uuid, PathBuf>,
    project: &FsPath,
    id: Uuid,
) -> Result<PathBuf, WebError> {
    let denied = || WebError::forbidden("runtimeActivityScopeDenied");
    let session = store.load(id).map_err(|_| denied())?;
    let parent = session.parent_session_id.and_then(|id| store.load(id).ok());
    if belongs_to_project(&session, parent.as_ref(), allowed, targets, project) {
        Ok(session.workspace)
    } else {
        Err(denied())
    }
}

fn belongs_to_project(
    session: &Session,
    parent: Option<&Session>,
    allowed: &HashSet<PathBuf>,
    targets: &HashMap<Uuid, PathBuf>,
    project: &FsPath,
) -> bool {
    if !allowed.contains(project) {
        return false;
    }
    if let Some(target) = targets.get(&session.id) {
        // A cross-project child belongs to its authorized target only.
        return target == project;
    }
    if allowed.contains(&session.workspace) {
        session.workspace == project
    } else {
        parent.is_some_and(|parent| parent.workspace == project)
    }
}

fn warn_failure(context: &str, error: &impl std::fmt::Display) {
    eprintln!(
        "warning: {context} error={}",
        willdeep_core::provider::safe_error_detail(&error.to_string())
    );
}

fn project_attention(entries: Vec<attention::WorkspaceAttention>) -> Rows<AttentionRow> {
    Rows::from_items(entries.into_iter().map(|entry| {
        let reasons = entry
            .reasons
            .into_iter()
            .map(|reason| AttentionReasonRow {
                status: reason.status,
                failure_domain: reason.failure_domain,
                exit_code: reason.exit_code,
            })
            .collect::<Vec<_>>();
        let statuses = reasons
            .iter()
            .map(|reason| reason.status)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        AttentionRow {
            // A registered root, not display text: keep it exact so the host can
            // switch to the workspace. `project` carries the redacted label.
            workspace: entry.workspace.to_string_lossy().into_owned(),
            project: entry.workspace_name,
            session_id: entry.session_id,
            active_turn_id: entry.active_turn_id,
            title: entry.title,
            statuses,
            reasons,
            approvals: entry
                .approvals
                .into_iter()
                .map(|gate| ApprovalRow {
                    id: gate.id,
                    title: gate.title,
                    summary: gate.summary,
                })
                .collect(),
        }
    }))
}

fn session_agent_ids(snapshot: &RuntimeSnapshot, session: Uuid) -> HashSet<Uuid> {
    snapshot
        .tasks
        .iter()
        .filter(|task| task.session_id == Some(session))
        .filter_map(|task| task.agent_id)
        .collect()
}

fn session_root_agents(snapshot: &RuntimeSnapshot, session: Uuid) -> Vec<Uuid> {
    let owned = session_agent_ids(snapshot, session);
    snapshot
        .agents
        .iter()
        .filter(|agent| agent.parent_id.is_none() && owned.contains(&agent.id))
        .map(|agent| agent.id)
        .collect()
}

async fn project_teams(home: &FsPath, agents: Vec<Uuid>) -> (Vec<TeamRow>, bool) {
    let mut teams = Vec::new();
    let mut unavailable = false;
    for agent in agents {
        match remote_agent_team(home, agent).await {
            Ok(team) => teams.push(project_team(team)),
            Err(error) => {
                warn_failure("runtime_activity_team_failed", &error);
                unavailable = true;
            }
        }
    }
    (teams, unavailable)
}

fn project_team(team: AgentTeamSummary) -> TeamRow {
    TeamRow {
        parent_session_id: team.parent_session_id,
        family_session_id: team.family_session_id,
        policy: team.policy.map(|policy| TeamPolicyRow {
            max_concurrent: policy.max_concurrent,
            max_queued: policy.max_queued,
            token_budget: policy.token_budget,
        }),
        running: team.running,
        queued: team.queued,
        completed_runs: team.completed_runs,
        workers: Rows::from_items(team.workers.into_iter().map(|worker| TeamWorkerRow {
            agent_id: worker.agent_id,
            run_count: worker.run_count,
            queue_position: worker.queue_position,
            latest_run: project_agent_run(worker.latest_run),
            cumulative_usage: UsageRow::from_summary(&worker.cumulative_usage),
        })),
        usage: UsageRow::from_summary(&team.usage),
        parent_usage: UsageRow::from_summary(&team.parent_usage),
        child_usage: UsageRow::from_summary(&team.child_usage),
        auxiliary_usage: UsageRow::from_summary(&team.auxiliary_usage),
        compression_usage: UsageRow::from_summary(&team.compression_usage),
        family_usage: UsageRow::from_summary(&team.family_usage),
        ledger_incomplete: team.ledger_incomplete,
    }
}

fn project_agent_runs(runs: Vec<AgentRun>, agent_id: Uuid) -> Vec<AgentRunRow> {
    runs.into_iter()
        .filter(|run| run.agent_id == agent_id)
        .map(project_agent_run)
        .collect()
}

fn project_agent_run(run: AgentRun) -> AgentRunRow {
    AgentRunRow {
        id: run.id,
        sequence: run.sequence,
        reason: run.reason,
        status: run.status,
        label: safe_label(&run.label),
        model: run.model.map(|model| safe_label(&model)),
        queued_at_ms: run.queued_at_ms,
        started_at_ms: run.started_at_ms,
        finished_at_ms: run.finished_at_ms,
        current_turn: run.current_turn,
        current_tool: run.current_tool.map(|tool| safe_label(&tool)),
        usage: UsageRow::from_summary(&run.usage),
        delivered: run.delivered,
    }
}

fn project_workflow_run(run: WorkflowRun) -> WorkflowRunRow {
    let mut usage = AgentUsageSummary::default();
    let mut nodes_completed = 0;
    let mut nodes_failed = 0;
    let mut nodes_cancelled = 0;
    let mut nodes_running = 0;
    let mut nodes_pending = 0;
    for node in &run.nodes {
        add_usage(&mut usage, &node.usage);
        match node.status {
            WorkflowNodeStatus::Completed => nodes_completed += 1,
            WorkflowNodeStatus::Failed | WorkflowNodeStatus::Interrupted => nodes_failed += 1,
            WorkflowNodeStatus::Blocked | WorkflowNodeStatus::Cancelled => nodes_cancelled += 1,
            WorkflowNodeStatus::Running
            | WorkflowNodeStatus::Dispatched
            | WorkflowNodeStatus::DispatchPending
            | WorkflowNodeStatus::Stopping => nodes_running += 1,
            WorkflowNodeStatus::Pending => nodes_pending += 1,
        }
    }
    WorkflowRunRow {
        id: run.id,
        revision: run.revision,
        definition_id: safe_label(&run.definition_id),
        status: run.status,
        created_at_ms: run.created_at_ms,
        finished_at_ms: run.finished_at_ms,
        node_total: run.nodes.len(),
        nodes_completed,
        nodes_failed,
        nodes_cancelled,
        nodes_running,
        nodes_pending,
        acknowledged: run.acknowledged,
        source_run_id: run.source_run_id,
        usage: UsageRow::from_summary(&usage),
    }
}

fn add_usage(total: &mut AgentUsageSummary, usage: &AgentUsageSummary) {
    total.uncertain_execution |= usage.uncertain_execution;
    total.model_calls = total.model_calls.saturating_add(usage.model_calls);
    total.unknown_usage_calls = total
        .unknown_usage_calls
        .saturating_add(usage.unknown_usage_calls);
    total.input_tokens = add_optional(total.input_tokens, usage.input_tokens);
    total.cache_read_tokens = add_optional(total.cache_read_tokens, usage.cache_read_tokens);
    total.output_tokens = add_optional(total.output_tokens, usage.output_tokens);
    total.total_tokens = add_optional(total.total_tokens, usage.total_tokens);
    total.accounted_tokens = total
        .accounted_tokens
        .saturating_add(usage.accounted_tokens);
}

fn add_optional(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.saturating_add(right)),
        (Some(left), None) => Some(left),
        (None, Some(right)) => Some(right),
        (None, None) => None,
    }
}

fn project_session(snapshot: RuntimeSnapshot, session: Uuid) -> SessionActivity {
    let owned_tasks = snapshot
        .tasks
        .into_iter()
        .filter(|task| task.session_id == Some(session));
    let task_ids = owned_tasks
        .clone()
        .map(|task| task.id)
        .collect::<HashSet<_>>();
    let agent_ids = owned_tasks
        .clone()
        .filter_map(|task| task.agent_id)
        .collect::<HashSet<_>>();
    let agents = snapshot
        .agents
        .into_iter()
        .filter(|agent| agent_ids.contains(&agent.id));
    let mut workers = std::collections::HashMap::new();
    for agent in agents.clone() {
        if let Some(parent) = agent.parent_id {
            *workers.entry(parent).or_insert(0) += 1;
        }
    }
    SessionActivity {
        tasks: Rows::from_items(owned_tasks.rev().map(|task| {
            let task = web_runtime_task(task);
            TaskRow {
                id: task.id,
                status: task.status,
                elapsed_seconds: task.elapsed_seconds,
                profile: task.profile.map(|profile| safe_label(&profile)),
                exit_code: task.exit_code,
                failure_domain: task.failure_domain,
            }
        })),
        agents: Rows::from_items(agents.map(|agent| {
            let agent = web_runtime_agent(agent);
            AgentRow {
                id: agent.id,
                parent_id: agent.parent_id,
                name: agent.label.map(|name| safe_label(&name)),
                status: agent.status,
                profile: agent.profile.map(|profile| safe_label(&profile)),
                model: agent.model.map(|model| safe_label(&model)),
                current_turn: agent.current_turn,
                current_tool: agent.current_tool.map(|tool| safe_label(&tool)),
                retry_wait: agent.retry_wait,
                background: agent.background,
                dedicated_worktree: agent.dedicated_worktree,
                worktree_branch: agent.worktree_branch.map(|branch| safe_label(&branch)),
                total_tokens: agent.total_tokens,
                elapsed_seconds: agent.elapsed_seconds,
                workers: workers.get(&agent.id).copied().unwrap_or_default(),
            }
        })),
        tools: Rows::from_items(
            snapshot
                .tools
                .into_iter()
                .filter(|tool| tool.session_id == Some(session) && task_ids.contains(&tool.task_id))
                .map(|tool| ToolRow {
                    name: safe_label(&tool.name),
                    status: tool.status,
                    started_at_ms: tool.started_at_ms,
                    duration_ms: tool
                        .completed_at_ms
                        .map(|end| end.saturating_sub(tool.started_at_ms)),
                }),
        ),
        artifacts: Rows::from_items(
            snapshot
                .artifacts
                .into_iter()
                .filter(|artifact| {
                    artifact.session_id == Some(session) && task_ids.contains(&artifact.task_id)
                })
                .map(|artifact| ArtifactRow {
                    title: safe_label(&artifact.title),
                    kind: artifact.kind,
                    item_count: artifact.item_count,
                    created_at: artifact.created_at,
                }),
        ),
        events: Rows {
            total: 0,
            items: Vec::new(),
        },
        teams: Rows {
            total: 0,
            items: Vec::new(),
        },
        team_statistics_unavailable: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::tui_bridge::{RemoteAttentionSnapshot, RemoteTask};
    use serde_json::{Value, json};
    use willdeep_runtime_protocol::workflow::{WorkflowLimits, WorkflowSpecV1};
    use willdeep_runtime_protocol::{RuntimeArtifact, RuntimeTask, RuntimeTool, TaskStatus};

    #[tokio::test]
    async fn bundled_page_requires_fresh_approval_and_enablement() {
        let home =
            std::env::temp_dir().join(format!("willdeep-runtime-activity-test-{}", Uuid::new_v4()));
        let root = PluginHost::shared_root(&home)
            .join(PACKAGE.id)
            .join(PACKAGE.version);
        crate::builtin_plugins::write_package(&PACKAGE, &root).unwrap();
        let host = PluginHost::discover_live(&home).unwrap();
        let package = host.package(PACKAGE.id).unwrap();
        assert!(has_bundled_page(&package));
        assert!(package.mcp_servers.is_empty());
        assert_eq!(
            package.localized("destination.activity", "zh-CN"),
            "Runtime 活动"
        );
        assert_eq!(
            package.localized("destination.activity", "en"),
            "Runtime Activity"
        );
        assert_eq!(authorize(&host).unwrap_err().status, StatusCode::FORBIDDEN);
        host.approve(PACKAGE.id, 1).await.unwrap();
        assert_eq!(authorize(&host).unwrap_err().status, StatusCode::FORBIDDEN);
        host.set_enabled(PACKAGE.id, true).await.unwrap().unwrap();
        authorize(&host).unwrap();
        host.set_enabled(PACKAGE.id, false).await.unwrap().unwrap();
        assert_eq!(authorize(&host).unwrap_err().status, StatusCode::FORBIDDEN);
        host.set_enabled(PACKAGE.id, true).await.unwrap().unwrap();
        std::fs::write(root.join("ui/activity.js"), "/* locally edited */").unwrap();
        assert_eq!(authorize(&host).unwrap_err().status, StatusCode::FORBIDDEN);
        host.approve(PACKAGE.id, 2).await.unwrap();
        host.set_enabled(PACKAGE.id, true).await.unwrap().unwrap();
        assert_eq!(authorize(&host).unwrap_err().status, StatusCode::FORBIDDEN);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[tokio::test]
    async fn a_newer_package_version_is_not_authorized() {
        let home = std::env::temp_dir().join(format!(
            "willdeep-runtime-activity-version-test-{}",
            Uuid::new_v4()
        ));
        let shared = PluginHost::shared_root(&home).join(PACKAGE.id);
        let current = shared.join(PACKAGE.version);
        crate::builtin_plugins::write_package(&PACKAGE, &current).unwrap();
        let newer = shared.join("999.0.0");
        crate::builtin_plugins::write_package(&PACKAGE, &newer).unwrap();
        let manifest = newer.join(".codex-plugin/plugin.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        value["version"] = json!("999.0.0");
        std::fs::write(&manifest, serde_json::to_vec(&value).unwrap()).unwrap();

        let host = PluginHost::discover_live(&home).unwrap();
        assert_eq!(host.package(PACKAGE.id).unwrap().version, "999.0.0");
        host.approve(PACKAGE.id, 1).await.unwrap();
        host.set_enabled(PACKAGE.id, true).await.unwrap().unwrap();
        // A newer installed package is not the version this binary bundles.
        assert_eq!(authorize(&host).unwrap_err().status, StatusCode::FORBIDDEN);
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[tokio::test]
    async fn control_permission_is_required_separately() {
        let home = std::env::temp_dir().join(format!(
            "willdeep-runtime-activity-control-test-{}",
            Uuid::new_v4()
        ));
        let root = PluginHost::shared_root(&home)
            .join(PACKAGE.id)
            .join(PACKAGE.version);
        crate::builtin_plugins::write_package(&PACKAGE, &root).unwrap();
        // Simulate an older or revoked package that still reads activity but
        // was never granted the new control permission.
        let manifest = root.join(".willdeep-plugin/plugin.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        value["permissions"] = json!(["runtime.activity.read"]);
        std::fs::write(&manifest, serde_json::to_vec(&value).unwrap()).unwrap();

        let host = PluginHost::discover_live(&home).unwrap();
        host.approve(PACKAGE.id, 1).await.unwrap();
        host.set_enabled(PACKAGE.id, true).await.unwrap().unwrap();
        authorize(&host).unwrap();
        assert_eq!(
            authorize_for(&host, PluginPermission::RuntimeActivityControl)
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn approval_ownership_is_reversed_from_the_gate_not_the_page() {
        let session = Uuid::new_v4();
        let task = Uuid::new_v4();
        let approval = Uuid::new_v4();
        let snapshot = RemoteAttentionSnapshot {
            sessions: Vec::new(),
            tasks: vec![RuntimeTask {
                id: task,
                session_id: Some(session),
                agent_id: None,
                turn_id: None,
                event_start_sequence: 0,
                workspace: None,
                profile: None,
                prompt_excerpt: None,
                origin_client: None,
                status: TaskStatus::WaitingApproval,
                created_at: 1,
                started_at: Some(1),
                completed_at: None,
                exit_code: None,
                failure_domain: None,
            }],
            approvals: vec![willdeep_runtime_protocol::PendingApproval {
                parked: false,
                id: approval,
                task_id: task,
                description: "Run `cargo test`?".to_owned(),
                always_allow_available: false,
                task_allow_available: false,
                allow_delayed_review: false,
                created_at: 1,
            }],
            questions: Vec::new(),
        };
        assert_eq!(
            attention::approval_owner(&snapshot, approval),
            Some(session)
        );
        // A gate that is no longer pending (or was never part of this snapshot)
        // has no owner, so the route can report it as gone.
        assert_eq!(attention::approval_owner(&snapshot, Uuid::new_v4()), None);

        let orphan = RemoteAttentionSnapshot {
            tasks: vec![RuntimeTask {
                id: task,
                session_id: None,
                ..snapshot.tasks[0].clone()
            }],
            ..snapshot
        };
        let orphan_approval = orphan.approvals[0].id;
        assert_eq!(attention::approval_owner(&orphan, orphan_approval), None);
    }

    #[test]
    fn registered_project_is_rechecked_for_the_gate_session() {
        use willdeep_core::SessionDigest;
        let parent = Uuid::new_v4();
        let child = Uuid::new_v4();
        let outsider = Uuid::new_v4();
        let digest = |id, workspace: &str, parent_session_id| SessionDigest {
            id,
            started_by: None,
            parent_session_id,
            delegation_read_only: false,
            delegation_detached: false,
            title: "Session".to_owned(),
            workspace: workspace.into(),
            created_at: 1,
            updated_at: 1,
            pinned_at: None,
            has_user_input: true,
            message_count: 1,
            preview: None,
            bridged: false,
        };
        let digests = vec![
            digest(parent, "/project", None),
            digest(child, "/worktrees/child", Some(parent)),
            digest(outsider, "/private", None),
        ];
        let allowed = vec![PathBuf::from("/project")];
        let targets = HashMap::from([(child, PathBuf::from("/other-project"))]);
        // A cross-project child is attributed to its target, not its parent,
        // and stays invisible while that target is outside the allowlist.
        assert_eq!(
            attention::session_project_root(&digests, &allowed, &targets, child),
            None
        );
        assert_eq!(
            attention::session_project_root(
                &digests,
                &[PathBuf::from("/project"), PathBuf::from("/other-project")],
                &targets,
                child
            ),
            Some(PathBuf::from("/other-project"))
        );
        assert_eq!(
            attention::session_project_root(&digests, &allowed, &HashMap::new(), child),
            Some(PathBuf::from("/project"))
        );
        assert_eq!(
            attention::session_project_root(&digests, &allowed, &HashMap::new(), parent),
            Some(PathBuf::from("/project"))
        );
        assert_eq!(
            attention::session_project_root(&digests, &allowed, &HashMap::new(), outsider),
            None
        );
        assert_eq!(
            attention::session_project_root(&digests, &allowed, &HashMap::new(), Uuid::new_v4()),
            None
        );
    }

    #[test]
    fn approval_gate_keeps_only_the_redacted_title_and_summary() {
        let gate = attention::approval_gate(&willdeep_runtime_protocol::PendingApproval {
            parked: false,
            id: Uuid::new_v4(),
            task_id: Uuid::new_v4(),
            description: "Run `curl --api-key PRIVATEVALUE`?\nSECOND_LINE_BODY".to_owned(),
            always_allow_available: false,
            task_allow_available: false,
            allow_delayed_review: false,
            created_at: 1,
        });
        assert!(gate.title.contains("[REDACTED]"));
        assert!(!gate.title.contains("PRIVATEVALUE"));
        assert_eq!(gate.summary, "SECOND_LINE_BODY");
    }

    #[test]
    fn session_must_belong_to_the_selected_registered_project() {
        let project = PathBuf::from("project");
        let other = PathBuf::from("other-project");
        let allowed = HashSet::from([project.clone(), other.clone()]);
        let parent = Session::new(project.clone(), None, "");
        let foreign = Session::new(other.clone(), None, "");
        let child = Session::new(PathBuf::from("delegated-worktree"), None, "");
        for (session, origin, selected, expected) in [
            (&parent, None, &project, true),
            (&parent, None, &other, false),
            (&foreign, Some(&parent), &project, false),
            (&child, Some(&parent), &project, true),
            (&child, Some(&foreign), &project, false),
            (&child, None, &project, false),
            (&child, Some(&parent), &child.workspace, false),
        ] {
            assert_eq!(
                belongs_to_project(session, origin, &allowed, &HashMap::new(), selected),
                expected
            );
        }
        assert!(
            serde_json::from_value::<Scope>(serde_json::json!({
                "workspace": "project", "session": null, "task_id": Uuid::new_v4(),
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<AgentRunsScope>(serde_json::json!({
                "workspace": "project", "session": Uuid::new_v4(),
                "agent_id": Uuid::new_v4(), "task_id": Uuid::new_v4(),
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<WorkflowScope>(serde_json::json!({
                "workspace": "project", "session": Uuid::new_v4(), "agent_id": Uuid::new_v4(),
            }))
            .is_err()
        );
    }

    #[test]
    fn attention_projection_keeps_failure_detail_without_changing_statuses() {
        let session = Uuid::new_v4();
        let gate = Uuid::new_v4();
        let rows = project_attention(vec![attention::WorkspaceAttention {
            workspace: PathBuf::from("/project-a"),
            workspace_name: "Alpha".to_owned(),
            session_id: session,
            title: Some("Approval".to_owned()),
            active_turn_id: None,
            reasons: vec![
                attention::WebAttentionReason {
                    status: AttentionStatus::Failed,
                    failure_domain: Some("provider"),
                    exit_code: Some(17),
                },
                attention::WebAttentionReason {
                    status: AttentionStatus::WaitingApproval,
                    failure_domain: None,
                    exit_code: None,
                },
            ],
            approvals: vec![attention::WebAttentionGate {
                id: gate,
                title: "Run `cargo test`?".to_owned(),
                summary: "crates/willdeep-cli".to_owned(),
            }],
        }]);
        assert_eq!(rows.total, 1);
        let row = &rows.items[0];
        assert_eq!(row.project, "Alpha");
        assert_eq!(row.workspace, "/project-a");
        assert_eq!(
            row.statuses,
            vec![AttentionStatus::WaitingApproval, AttentionStatus::Failed,]
        );
        assert_eq!(row.reasons.len(), 2);
        assert_eq!(row.reasons[0].failure_domain, Some("provider"));
        assert_eq!(row.reasons[0].exit_code, Some(17));
        assert_eq!(row.reasons[1].failure_domain, None);
        assert_eq!(row.approvals.len(), 1);
        assert_eq!(row.approvals[0].id, gate);
        assert_eq!(row.approvals[0].title, "Run `cargo test`?");
    }

    #[test]
    fn projection_filters_session_and_task_ownership_and_bounds_public_rows() {
        let session = Uuid::new_v4();
        let other = Uuid::new_v4();
        let task = Uuid::new_v4();
        let foreign_task = Uuid::new_v4();
        let agent = Uuid::new_v4();
        let runtime_task = |id, session_id| RemoteTask {
            id,
            session_id: Some(session_id),
            agent_id: Some(agent),
            turn_id: None,
            profile: Some("private-provider-profile".to_owned()),
            status: TaskStatus::Completed,
            created_at: 100,
            started_at: Some(100),
            completed_at: Some(105),
            exit_code: Some(7),
            failure_domain: None,
        };
        let tool = |task_id, session_id, name: &str| RuntimeTool {
            id: Uuid::new_v4(),
            task_id,
            session_id,
            turn_id: None,
            agent_id: agent,
            name: name.to_owned(),
            status: ToolStatus::Completed,
            started_at_ms: 1000,
            completed_at_ms: Some(3000),
        };
        let mut tools = (0..ROW_LIMIT + 1)
            .map(|_| tool(task, Some(session), "tool"))
            .collect::<Vec<_>>();
        tools.extend([
            tool(foreign_task, Some(session), "foreign task name"),
            tool(task, Some(other), "foreign session name"),
            tool(task, None, "unowned tool name"),
        ]);
        let output = project_session(
            RuntimeSnapshot {
                queue: None,
                attention: Vec::new(),
                agents: vec![crate::daemon::tui_bridge::RemoteAgent {
                    id: agent,
                    parent_id: None,
                    label: Some("worker --api-key TEST_PRIVATE_VALUE".to_owned()),
                    background: true,
                    profile: Some("private-provider-profile".to_owned()),
                    model: Some("private-model".to_owned()),
                    status: willdeep_core::RuntimeStatus::Working,
                    current_turn: 2,
                    current_tool: Some("shell".to_owned()),
                    retry_wait: Some(AgentRetryWait {
                        attempt: 1,
                        delay_ms: 500,
                    }),
                    total_tokens: Some(12),
                    max_turns: None,
                    token_budget: None,
                    timeout_seconds: None,
                    report: Some("PRIVATE_REPORT_VALUE".to_owned()),
                    workspace: PathBuf::from("project"),
                    worktree_branch: Some("feature/private".to_owned()),
                    dedicated_worktree: true,
                    started_at: Some(100),
                    created_at: 100,
                    completed_at: None,
                }],
                gates: Vec::new(),
                runtime_version: None,
                runtime_diagnostic: None,
                event_sequence: None,
                mobile: None,
                tasks: vec![
                    runtime_task(task, session),
                    runtime_task(foreign_task, other),
                ],
                tools,
                artifacts: vec![RuntimeArtifact {
                    id: Uuid::new_v4(),
                    kind: ArtifactKind::WorkspaceChange,
                    session_id: Some(session),
                    turn_id: None,
                    task_id: task,
                    agent_id: agent,
                    title: "result --api-key TEST_PRIVATE_VALUE".to_owned(),
                    source_id: "/private/artifact/path".to_owned(),
                    item_count: 2,
                    created_at: 100,
                }],
            },
            session,
        );
        assert_eq!(output.tasks.total, 1);
        assert_eq!(
            output.tasks.items[0].profile.as_deref(),
            Some("private-provider-profile")
        );
        assert_eq!(output.tasks.items[0].exit_code, Some(7));
        assert_eq!(output.agents.total, 1);
        let agent_row = &output.agents.items[0];
        assert!(agent_row.background);
        assert!(agent_row.dedicated_worktree);
        assert_eq!(agent_row.current_turn, 2);
        assert_eq!(agent_row.current_tool.as_deref(), Some("shell"));
        assert_eq!(
            agent_row.retry_wait.as_ref().map(|wait| wait.attempt),
            Some(1)
        );
        assert_eq!(agent_row.workers, 0);
        assert_eq!(output.tools.total, ROW_LIMIT + 1);
        assert_eq!(output.tools.items.len(), ROW_LIMIT);
        assert_eq!(
            output.artifacts.items[0].title,
            "result --api-key [REDACTED]"
        );
        let json = serde_json::to_string(&output).unwrap();
        for private in [
            "/private/artifact",
            "TEST_PRIVATE_VALUE",
            "PRIVATE_REPORT_VALUE",
            "foreign task name",
            "foreign session name",
            "unowned tool name",
        ] {
            assert!(!json.contains(private));
        }
        assert!(json.contains("private-provider-profile"));
        assert!(json.contains("private-model"));
        assert_eq!(
            safe_label(&"界".repeat(attention::LABEL_LIMIT + 1))
                .chars()
                .count(),
            attention::LABEL_LIMIT
        );
    }

    fn private_agent_run() -> AgentRun {
        AgentRun {
            id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            agent_id: Uuid::new_v4(),
            parent_session_id: Uuid::new_v4(),
            workflow_owner: None,
            sequence: 3,
            reason: AgentRunReason::Retry,
            status: AgentStatus::Completed,
            label: "inspect --api-key TEST_PRIVATE_VALUE".to_owned(),
            model: Some("private-model".to_owned()),
            worker: None,
            queued_at_ms: 10,
            started_at_ms: Some(20),
            finished_at_ms: Some(30),
            max_turns: None,
            token_budget: None,
            timeout_seconds: None,
            current_turn: 2,
            current_tool: Some("shell".to_owned()),
            usage: AgentUsageSummary {
                model_calls: 1,
                total_tokens: Some(9),
                ..AgentUsageSummary::default()
            },
            report: Some("PRIVATE_REPORT_VALUE".to_owned()),
            delivered: true,
        }
    }

    #[test]
    fn agent_run_projection_omits_reports_and_redacts_labels() {
        let run = project_agent_run(private_agent_run());
        let json = serde_json::to_string(&run).unwrap();
        assert!(!json.contains("PRIVATE_REPORT_VALUE"));
        assert!(!json.contains("TEST_PRIVATE_VALUE"));
        assert!(!json.contains("request_id"));
        assert!(!json.contains("parent_session_id"));
        assert_eq!(run.status, AgentStatus::Completed);
        assert_eq!(run.reason, AgentRunReason::Retry);
        assert_eq!(run.usage.total_tokens, Some(9));
    }

    #[test]
    fn agent_run_history_keeps_only_the_requested_agents_runs() {
        let agent = Uuid::new_v4();
        let mut mine = private_agent_run();
        mine.agent_id = agent;
        let mut foreign = private_agent_run();
        foreign.agent_id = Uuid::new_v4();
        let rows = project_agent_runs(vec![mine, foreign], agent);
        assert_eq!(
            rows.len(),
            1,
            "a root Agent card must not absorb worker runs"
        );
    }

    #[test]
    fn workflow_projection_keeps_only_summary_fields() {
        let run = WorkflowRun {
            id: Uuid::new_v4(),
            revision: 4,
            parent_session_id: Uuid::new_v4(),
            definition_id: "definition".to_owned(),
            spec: WorkflowSpecV1 {
                version: 1,
                id: "definition".to_owned(),
                name: "Private workflow name".to_owned(),
                input_schema: None,
                phases: Vec::new(),
                nodes: Vec::new(),
                output: json!({"SPEC_OUTPUT": "SPEC_SECRET"}),
            },
            input: json!({"INPUT_SECRET": "INPUT_SECRET"}),
            limits: WorkflowLimits::default(),
            status: WorkflowRunStatus::Running,
            nodes: Vec::new(),
            output: Some(json!({"OUTPUT_SECRET": "OUTPUT_SECRET"})),
            report: Some("REPORT_SECRET".to_owned()),
            error: Some("ERROR_SECRET".to_owned()),
            created_at_ms: 1,
            finished_at_ms: None,
            source_run_id: None,
            acknowledged: false,
        };
        let row = project_workflow_run(run);
        let value: Value = serde_json::to_value(&row).unwrap();
        let json = value.to_string();
        for private in [
            "Private workflow name",
            "SPEC_SECRET",
            "INPUT_SECRET",
            "OUTPUT_SECRET",
            "REPORT_SECRET",
            "ERROR_SECRET",
        ] {
            assert!(!json.contains(private));
        }
        for key in ["spec", "input", "output", "report", "error", "nodes"] {
            assert!(value.get(key).is_none(), "workflow summary leaked {key}");
        }
        assert_eq!(value["status"], json!("running"));
        assert_eq!(value["definition_id"], json!("definition"));
        assert_eq!(value["node_total"], json!(0));
        assert_eq!(value["revision"], json!(4));
    }
}
