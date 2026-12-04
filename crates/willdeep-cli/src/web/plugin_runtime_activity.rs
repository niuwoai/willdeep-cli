//! The bundled page's read-only view. The iframe supplies neither a scope nor a
//! runtime object ID. The browser host supplies its current workspace and session.

use std::collections::HashSet;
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
use willdeep_runtime_protocol::{ArtifactKind, ToolStatus};

use super::attention::{self, AttentionStatus};
use super::{
    WebError, WebState, read_runtime_events, registered_web_workspaces,
    select_registered_workspace, web_kernel_event, web_runtime_agent, web_runtime_task,
};
use crate::builtin_plugins::runtime_activity_package::{PACKAGE, has_bundled_page};
use crate::daemon::tui_bridge::RuntimeSnapshot;
use crate::plugin_web::PluginWebState;

const ROW_LIMIT: usize = 30;
const LABEL_LIMIT: usize = 160;

pub(super) fn routes(state: Arc<WebState>, plugins: Arc<PluginWebState>) -> Router {
    Router::new()
        .route("/api/plugins/{plugin}/runtime-activity", post(read))
        .with_state(state)
        .layer(Extension(plugins))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    workspace: String,
    session: Option<Uuid>,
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
    session_id: Uuid,
    active_turn_id: Option<Uuid>,
    title: Option<String>,
    statuses: Vec<AttentionStatus>,
}

#[derive(Serialize)]
struct SessionActivity {
    tasks: Rows<TaskRow>,
    agents: Rows<AgentRow>,
    tools: Rows<ToolRow>,
    artifacts: Rows<ArtifactRow>,
    events: Rows<EventRow>,
}

#[derive(Serialize)]
struct TaskRow {
    id: Uuid,
    status: &'static str,
    elapsed_seconds: u64,
    failure_domain: Option<&'static str>,
}

#[derive(Serialize)]
struct AgentRow {
    id: Uuid,
    name: Option<String>,
    status: &'static str,
    elapsed_seconds: u64,
    total_tokens: Option<u64>,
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
    title: Option<String>,
    kind: String,
    delivery_state: String,
    created_at: String,
}

async fn read(
    State(state): State<Arc<WebState>>,
    Extension(plugins): Extension<Arc<PluginWebState>>,
    Path(plugin): Path<String>,
    Json(scope): Json<Scope>,
) -> Result<Json<Activity>, WebError> {
    if plugin != PACKAGE.id {
        return Err(WebError::forbidden("runtimeActivityDenied"));
    }
    let host = plugins.host().await.map_err(|error| {
        eprintln!("warning: runtime_activity_plugin_host_failed error={error}");
        WebError::internal("runtimeActivityUnavailable")
    })?;
    authorize_request(host.clone()).await?;

    let allowed = registered_web_workspaces(&state).await?;
    let project = select_registered_workspace(allowed.clone(), Some(&scope.workspace))?.root;
    let details = async {
        let Some(id) = scope.session else {
            return Ok(None);
        };
        let home = state.home.clone();
        let allowed = allowed
            .into_iter()
            .map(|workspace| workspace.root)
            .collect();
        let project = project.clone();
        let workspace = tokio::task::spawn_blocking(move || {
            session_workspace(&SessionStore::new(&home), &allowed, &project, id)
        })
        .await
        .map_err(|_| WebError::internal("runtimeActivityUnavailable"))??;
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
        let home = state.home.clone();
        let events = tokio::task::spawn_blocking(move || read_runtime_events(&home, id))
            .await
            .map_err(|_| WebError::internal("runtimeActivityUnavailable"))??;
        let mut activity = project_session(snapshot, id);
        activity.events = Rows::from_items(
            events
                .iter()
                .filter(|event| event.session_id == id && event.audience.user)
                .map(web_kernel_event)
                .map(|event| EventRow {
                    title: event.title_excerpt.map(|title| safe_label(&title)),
                    kind: safe_label(&event.kind),
                    delivery_state: event.delivery_state,
                    created_at: safe_label(&event.created_at),
                }),
        );
        Ok(Some(activity))
    };
    let (attention, session) =
        tokio::try_join!(attention::attention_sessions(&state, &project), details)?;
    // Recheck before publishing, including a concurrent disable or package change.
    authorize_request(host).await?;
    Ok(Json(Activity {
        attention: Rows::from_items(attention.into_iter().map(|entry| {
            let statuses = entry
                .reasons
                .into_iter()
                .map(|reason| reason.status)
                .collect::<std::collections::BTreeSet<_>>();
            AttentionRow {
                session_id: entry.session_id,
                active_turn_id: entry.active_turn_id,
                title: entry.title,
                statuses: statuses.into_iter().collect(),
            }
        })),
        session,
    }))
}

async fn authorize_request(host: Arc<PluginHost>) -> Result<(), WebError> {
    tokio::task::spawn_blocking(move || authorize(&host))
        .await
        .map_err(|_| WebError::internal("runtimeActivityUnavailable"))?
}

fn authorize(host: &PluginHost) -> Result<(), WebError> {
    let denied = || WebError::forbidden("runtimeActivityDenied");
    let package = host
        .permitted_package(PACKAGE.id, PluginPermission::RuntimeActivityRead)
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

fn session_workspace(
    store: &SessionStore,
    allowed: &HashSet<PathBuf>,
    project: &FsPath,
    id: Uuid,
) -> Result<PathBuf, WebError> {
    let denied = || WebError::forbidden("runtimeActivityScopeDenied");
    let session = store.load(id).map_err(|_| denied())?;
    let parent = session.parent_session_id.and_then(|id| store.load(id).ok());
    if belongs_to_project(&session, parent.as_ref(), allowed, project) {
        Ok(session.workspace)
    } else {
        Err(denied())
    }
}

fn belongs_to_project(
    session: &Session,
    parent: Option<&Session>,
    allowed: &HashSet<PathBuf>,
    project: &FsPath,
) -> bool {
    allowed.contains(project)
        && if allowed.contains(&session.workspace) {
            session.workspace == project
        } else {
            parent.is_some_and(|parent| parent.workspace == project)
        }
}

fn safe_label(value: &str) -> String {
    willdeep_core::judge::redact_credentials(value)
        .chars()
        .filter(|ch| !ch.is_control())
        .take(LABEL_LIMIT)
        .collect()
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
                failure_domain: task.failure_domain,
            }
        })),
        agents: Rows::from_items(agents.map(|agent| {
            let agent = web_runtime_agent(agent);
            AgentRow {
                id: agent.id,
                name: agent.label.map(|name| safe_label(&name)),
                status: agent.status,
                elapsed_seconds: agent.elapsed_seconds,
                total_tokens: agent.total_tokens,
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::tui_bridge::RemoteTask;
    use willdeep_runtime_protocol::{RuntimeArtifact, RuntimeTool, TaskStatus};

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
                belongs_to_project(session, origin, &allowed, selected),
                expected
            );
        }
        assert!(
            serde_json::from_value::<Scope>(serde_json::json!({
                "workspace": "project", "session": null, "task_id": Uuid::new_v4(),
            }))
            .is_err()
        );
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
            exit_code: None,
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
                agents: Vec::new(),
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
        assert_eq!(output.tools.total, ROW_LIMIT + 1);
        assert_eq!(output.tools.items.len(), ROW_LIMIT);
        assert_eq!(
            output.artifacts.items[0].title,
            "result --api-key [REDACTED]"
        );
        let json = serde_json::to_string(&output).unwrap();
        for private in [
            "private-provider-profile",
            "private/artifact",
            "TEST_PRIVATE_VALUE",
            "foreign",
            "unowned",
        ] {
            assert!(!json.contains(private));
        }
        assert_eq!(
            safe_label(&"界".repeat(LABEL_LIMIT + 1)).chars().count(),
            LABEL_LIMIT
        );
    }
}
