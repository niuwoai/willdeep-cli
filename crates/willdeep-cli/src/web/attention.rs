use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use futures_util::{StreamExt, TryStreamExt};
use serde::Serialize;
use uuid::Uuid;
use willdeep_core::{SessionDigest, SessionStore};
use willdeep_runtime_protocol::{
    PendingApproval, RuntimeTask, RuntimeTurn, SessionStatus, TaskStatus, TurnStatus,
};

use super::{WebError, WebState, failure_domain_name, now_seconds, registered_web_workspaces};
use crate::daemon::tui_bridge::{self, RemoteAttentionSnapshot};

mod history;

const ATTENTION_TITLE_CHARS: usize = 160;
/// One slot of the sandboxed page. Keep it equal to the other plugin labels so a
/// long command never pushes the rest of the page out of view.
pub(super) const LABEL_LIMIT: usize = 160;
const LATEST_TURN_CONCURRENCY: usize = 4;

/// Redact and flatten one display label. Control characters (including line
/// breaks inside a command) would let the page render a fake second entry, so
/// they are dropped rather than escaped.
pub(super) fn safe_label(value: &str) -> String {
    willdeep_core::judge::redact_credentials(value)
        .chars()
        .filter(|ch| !ch.is_control())
        .take(LABEL_LIMIT)
        .collect()
}

#[derive(Debug, Serialize)]
pub(super) struct WebAttentionSession {
    pub session_id: Uuid,
    /// None lets each browser language supply its own safe, identifiable fallback.
    pub title: Option<String>,
    pub active_turn_id: Option<Uuid>,
    pub reasons: Vec<WebAttentionReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AttentionStatus {
    WaitingApproval,
    WaitingAnswer,
    Failed,
    Interrupted,
    Partial,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(super) struct WebAttentionReason {
    pub status: AttentionStatus,
    pub(super) failure_domain: Option<&'static str>,
    pub(super) exit_code: Option<i32>,
}

/// One pending Session across every registered Workspace. The sandboxed page
/// sees the owning project (so it can name it) and the already-redacted gates
/// that can be resolved from the page.
#[derive(Debug)]
pub(super) struct WorkspaceAttention {
    pub workspace: PathBuf,
    pub workspace_name: String,
    pub session_id: Uuid,
    pub title: Option<String>,
    pub active_turn_id: Option<Uuid>,
    pub reasons: Vec<WebAttentionReason>,
    pub approvals: Vec<WebAttentionGate>,
}

/// An approval the page may resolve. `title` is the runtime's first line
/// (usually the tool action) and `summary` is the next non-empty line. Both are
/// redacted and truncated; the raw argument body never leaves the host.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct WebAttentionGate {
    pub id: Uuid,
    pub title: String,
    pub summary: String,
}

/// The project scope is independent of the currently selected chat. Reuse the
/// same registered allowlist and parent-worktree attribution as the Session list.
pub(super) async fn attention_sessions(
    state: &WebState,
    workspace: &Path,
) -> Result<Vec<WebAttentionSession>, WebError> {
    let allowed = registered_web_workspaces(state)
        .await?
        .into_iter()
        .map(|workspace| workspace.root)
        .collect::<Vec<_>>();
    let home = state.home.clone();
    let digests = tokio::task::spawn_blocking(move || SessionStore::new(&home).digests())
        .await
        .map_err(|error| {
            WebError::internal(format!("load attention Session summaries: {error}"))
        })?;
    let visible = visible_sessions(&digests, &allowed, workspace);
    let mut snapshot = tui_bridge::remote_attention_snapshot(&state.home)
        .await
        .map_err(WebError::from_anyhow)?;
    let timestamp = now_seconds();
    let superseded = tui_bridge::superseded_runtime_tasks(&snapshot.tasks);
    let navigable = snapshot
        .sessions
        .iter()
        .filter(|session| {
            session.status != SessionStatus::Archived && visible.contains_key(&session.id)
        })
        .map(|session| session.id)
        .collect::<HashSet<_>>();
    // Task timestamps have one-second precision, and a queued Turn may have no
    // Task yet. Consult Turn identity before retaining a previous failure.
    let candidates = snapshot
        .tasks
        .iter()
        .filter(|task| unsettled(task.status) && tui_bridge::runtime_task_visible(task, timestamp))
        .filter(|task| !superseded.contains(&task.id))
        .filter_map(|task| task.session_id.filter(|id| navigable.contains(id)))
        .collect::<HashSet<_>>();
    let latest = futures_util::stream::iter(candidates)
        .map(|id| async move {
            let turn = tui_bridge::remote_latest_turn(&state.home, id)
                .await
                .map_err(WebError::from_anyhow)?;
            Ok::<_, WebError>((id, turn))
        })
        .buffer_unordered(LATEST_TURN_CONCURRENCY)
        .try_collect::<HashMap<_, _>>()
        .await?;
    history::exclude_nonblocking(&state.home, &mut snapshot, &latest, timestamp).await;
    Ok(aggregate_attention(&snapshot, &visible, &latest, timestamp))
}

/// Aggregate pending Sessions across every registered Workspace. The
/// registered list is still the permission boundary: a Session whose own
/// directory is not registered only joins through a registered parent.
pub(super) async fn attention_sessions_across_workspaces(
    state: &WebState,
) -> Result<Vec<WorkspaceAttention>, WebError> {
    let registered = registered_web_workspaces(state).await?;
    let allowed = registered
        .iter()
        .map(|workspace| workspace.root.clone())
        .collect::<Vec<_>>();
    let names = registered
        .into_iter()
        .map(|workspace| (workspace.root, workspace.name))
        .collect::<HashMap<_, _>>();
    let home = state.home.clone();
    let digests = tokio::task::spawn_blocking(move || SessionStore::new(&home).digests())
        .await
        .map_err(|error| {
            WebError::internal(format!("load attention Session summaries: {error}"))
        })?;
    let visible = visible_sessions_all(&digests, &allowed);
    let mut snapshot = tui_bridge::remote_attention_snapshot(&state.home)
        .await
        .map_err(WebError::from_anyhow)?;
    let timestamp = now_seconds();
    let superseded = tui_bridge::superseded_runtime_tasks(&snapshot.tasks);
    let candidates = snapshot
        .tasks
        .iter()
        .filter(|task| unsettled(task.status) && tui_bridge::runtime_task_visible(task, timestamp))
        .filter(|task| !superseded.contains(&task.id))
        .filter_map(|task| task.session_id.filter(|id| visible.contains_key(id)))
        .collect::<HashSet<_>>();
    let latest = futures_util::stream::iter(candidates)
        .map(|id| async move {
            let turn = tui_bridge::remote_latest_turn(&state.home, id)
                .await
                .map_err(WebError::from_anyhow)?;
            Ok::<_, WebError>((id, turn))
        })
        .buffer_unordered(LATEST_TURN_CONCURRENCY)
        .try_collect::<HashMap<_, _>>()
        .await?;
    history::exclude_nonblocking(&state.home, &mut snapshot, &latest, timestamp).await;
    Ok(aggregate_workspace_attention(
        &snapshot, &visible, &names, &latest, timestamp,
    ))
}

fn visible_sessions<'a>(
    digests: &'a [SessionDigest],
    allowed: &[std::path::PathBuf],
    workspace: &Path,
) -> HashMap<Uuid, &'a SessionDigest> {
    let index = digests
        .iter()
        .map(|session| (session.id, session))
        .collect::<HashMap<_, _>>();
    digests
        .iter()
        .filter(|session| {
            let project = if allowed.contains(&session.workspace) {
                Some(&session.workspace)
            } else {
                session
                    .parent_session_id
                    .and_then(|parent| index.get(&parent))
                    .map(|parent| &parent.workspace)
                    .filter(|root| allowed.contains(root))
            };
            project.is_some_and(|root| root == workspace)
        })
        .map(|session| (session.id, session))
        .collect()
}

fn visible_sessions_all<'a>(
    digests: &'a [SessionDigest],
    allowed: &[PathBuf],
) -> HashMap<Uuid, (&'a SessionDigest, PathBuf)> {
    let index = digests
        .iter()
        .map(|session| (session.id, session))
        .collect::<HashMap<_, _>>();
    digests
        .iter()
        .filter_map(|session| {
            project_root(session, &index, allowed).map(|root| (session.id, (session, root)))
        })
        .collect()
}

/// The registered project that owns a Session. A Session whose own directory
/// is registered is its own project; a delegated worktree follows its parent.
fn project_root(
    session: &SessionDigest,
    index: &HashMap<Uuid, &SessionDigest>,
    allowed: &[PathBuf],
) -> Option<PathBuf> {
    if allowed.contains(&session.workspace) {
        return Some(session.workspace.clone());
    }
    session
        .parent_session_id
        .and_then(|parent| index.get(&parent))
        .map(|parent| parent.workspace.clone())
        .filter(|root| allowed.contains(root))
}

/// Resolve a Session's owning registered project. `None` means the Session is
/// unknown or entirely outside the registered Workspaces. A cross-project child
/// belongs to its authorized target, never to its parent's project.
pub(super) fn session_project_root(
    digests: &[SessionDigest],
    allowed: &[PathBuf],
    targets: &HashMap<Uuid, PathBuf>,
    id: Uuid,
) -> Option<PathBuf> {
    if let Some(target) = targets.get(&id) {
        return allowed
            .iter()
            .any(|root| root == target)
            .then(|| target.clone());
    }
    let index = digests
        .iter()
        .map(|session| (session.id, session))
        .collect::<HashMap<_, _>>();
    // A grandchild inherits its parent's cross-project target.
    let mut ancestor = index.get(&id).and_then(|session| session.parent_session_id);
    for _ in 0..2 {
        let Some(current) = ancestor else { break };
        if let Some(target) = targets.get(&current) {
            return allowed
                .iter()
                .any(|root| root == target)
                .then(|| target.clone());
        }
        ancestor = index
            .get(&current)
            .and_then(|session| session.parent_session_id);
    }
    project_root(index.get(&id)?, &index, allowed)
}

/// Reverse the gate to its Session. The page never supplies either identity;
/// this mapping is the only source of truth for ownership checks.
pub(super) fn approval_owner(snapshot: &RemoteAttentionSnapshot, id: Uuid) -> Option<Uuid> {
    let task_id = snapshot
        .approvals
        .iter()
        .find(|approval| approval.id == id)?
        .task_id;
    snapshot
        .tasks
        .iter()
        .find(|task| task.id == task_id)?
        .session_id
}

pub(super) fn approval_gate(approval: &PendingApproval) -> WebAttentionGate {
    let mut lines = approval.description.lines();
    let title = lines.next().unwrap_or_default();
    let summary = lines
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    WebAttentionGate {
        id: approval.id,
        title: safe_label(title),
        summary: safe_label(summary),
    }
}

fn aggregate_workspace_attention(
    snapshot: &RemoteAttentionSnapshot,
    visible: &HashMap<Uuid, (&SessionDigest, PathBuf)>,
    names: &HashMap<PathBuf, String>,
    latest: &HashMap<Uuid, Option<RuntimeTurn>>,
    timestamp: u64,
) -> Vec<WorkspaceAttention> {
    let runtime_sessions = snapshot
        .sessions
        .iter()
        .filter(|session| session.status != SessionStatus::Archived)
        .map(|session| (session.id, session))
        .collect::<HashMap<_, _>>();
    let superseded = tui_bridge::superseded_runtime_tasks(&snapshot.tasks);
    let mut gates = HashMap::<Uuid, Vec<AttentionStatus>>::new();
    let mut approvals = HashMap::<Uuid, Vec<WebAttentionGate>>::new();
    for approval in &snapshot.approvals {
        gates
            .entry(approval.task_id)
            .or_default()
            .push(AttentionStatus::WaitingApproval);
        approvals
            .entry(approval.task_id)
            .or_default()
            .push(approval_gate(approval));
    }
    for question in &snapshot.questions {
        gates
            .entry(question.task_id)
            .or_default()
            .push(AttentionStatus::WaitingAnswer);
    }
    let mut sessions = HashMap::<Uuid, WorkspaceAttention>::new();
    for task in &snapshot.tasks {
        let Some(session_id) = task.session_id else {
            continue;
        };
        let (Some((digest, project)), Some(runtime)) =
            (visible.get(&session_id), runtime_sessions.get(&session_id))
        else {
            continue;
        };
        if !tui_bridge::runtime_task_visible(task, timestamp)
            || matches!(task.status, TaskStatus::Completed | TaskStatus::Cancelled)
        {
            continue;
        }
        if unsettled(task.status)
            && (superseded.contains(&task.id)
                || superseded_turn(task, latest.get(&session_id).and_then(Option::as_ref))
                || runtime
                    .active_turn_id
                    .is_some_and(|id| task.turn_id.is_some_and(|turn| turn != id)))
        {
            continue;
        }
        let status = match task.status {
            TaskStatus::WaitingApproval | TaskStatus::WaitingAnswer => None,
            TaskStatus::Failed => Some(AttentionStatus::Failed),
            TaskStatus::Interrupted => Some(AttentionStatus::Interrupted),
            TaskStatus::Partial => Some(AttentionStatus::Partial),
            _ => None,
        };
        let statuses = status
            .into_iter()
            .chain(gates.get(&task.id).into_iter().flatten().copied())
            .collect::<Vec<_>>();
        if statuses.is_empty() {
            continue;
        }
        let name = names
            .get(project)
            .map(|name| safe_label(name))
            .filter(|name| !name.is_empty())
            .or_else(|| {
                project
                    .file_name()
                    .map(|name| safe_label(&name.to_string_lossy()))
            })
            .unwrap_or_default();
        let entry = sessions
            .entry(session_id)
            .or_insert_with(|| WorkspaceAttention {
                workspace: project.clone(),
                workspace_name: name,
                session_id,
                title: safe_title(digest),
                active_turn_id: runtime.active_turn_id,
                reasons: Vec::new(),
                approvals: Vec::new(),
            });
        for status in statuses {
            let failed = matches!(
                status,
                AttentionStatus::Failed | AttentionStatus::Interrupted | AttentionStatus::Partial
            );
            entry.reasons.push(WebAttentionReason {
                status,
                failure_domain: failed
                    .then_some(task.failure_domain)
                    .flatten()
                    .map(failure_domain_name),
                exit_code: failed.then_some(task.exit_code).flatten(),
            });
        }
        if let Some(list) = approvals.get(&task.id) {
            entry.approvals.extend(list.iter().cloned());
        }
    }
    let mut sessions = sessions.into_values().collect::<Vec<_>>();
    for session in &mut sessions {
        session.reasons.sort();
        session.reasons.dedup();
        session.approvals.sort();
        session.approvals.dedup();
    }
    sessions.sort_by(|left, right| {
        left.reasons[0]
            .status
            .cmp(&right.reasons[0].status)
            .then_with(|| left.workspace_name.cmp(&right.workspace_name))
            .then_with(|| left.workspace.cmp(&right.workspace))
            .then_with(|| {
                right
                    .active_turn_id
                    .is_some()
                    .cmp(&left.active_turn_id.is_some())
            })
            .then_with(|| left.session_id.cmp(&right.session_id))
    });
    sessions
}

fn unsettled(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Failed | TaskStatus::Interrupted | TaskStatus::Partial
    )
}

fn superseded_turn(task: &RuntimeTask, latest: Option<&RuntimeTurn>) -> bool {
    let Some(latest) = latest else { return false };
    match task.turn_id {
        Some(turn_id) if turn_id != latest.id => true,
        Some(_) => {
            matches!(latest.status, TurnStatus::Completed | TurnStatus::Cancelled)
                || latest.active_task_id.is_some_and(|id| id != task.id)
        }
        None => latest.created_at > task.created_at,
    }
}

fn safe_title(session: &SessionDigest) -> Option<String> {
    let text = if willdeep_core::session_title::is_placeholder(&session.title) {
        session.preview.as_deref().unwrap_or_default()
    } else {
        &session.title
    };
    // Redact before truncation so a cutoff never turns a credential into an
    // unrecognizable prefix. Control characters do not belong in navigation.
    let title = willdeep_core::judge::redact_credentials(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|character| !character.is_control())
        .take(ATTENTION_TITLE_CHARS)
        .collect::<String>();
    (!title.is_empty()).then_some(title)
}

fn aggregate_attention(
    snapshot: &RemoteAttentionSnapshot,
    visible: &HashMap<Uuid, &SessionDigest>,
    latest: &HashMap<Uuid, Option<RuntimeTurn>>,
    timestamp: u64,
) -> Vec<WebAttentionSession> {
    let runtime_sessions = snapshot
        .sessions
        .iter()
        .filter(|session| session.status != SessionStatus::Archived)
        .map(|session| (session.id, session))
        .collect::<HashMap<_, _>>();
    let superseded = tui_bridge::superseded_runtime_tasks(&snapshot.tasks);
    let mut gates = HashMap::<Uuid, Vec<AttentionStatus>>::new();
    for approval in &snapshot.approvals {
        gates
            .entry(approval.task_id)
            .or_default()
            .push(AttentionStatus::WaitingApproval);
    }
    for question in &snapshot.questions {
        gates
            .entry(question.task_id)
            .or_default()
            .push(AttentionStatus::WaitingAnswer);
    }
    let mut sessions = HashMap::<Uuid, WebAttentionSession>::new();
    for task in &snapshot.tasks {
        let Some(session_id) = task.session_id else {
            continue;
        };
        let (Some(digest), Some(runtime)) =
            (visible.get(&session_id), runtime_sessions.get(&session_id))
        else {
            continue;
        };
        if !tui_bridge::runtime_task_visible(task, timestamp)
            || matches!(task.status, TaskStatus::Completed | TaskStatus::Cancelled)
        {
            continue;
        }
        if unsettled(task.status)
            && (superseded.contains(&task.id)
                || superseded_turn(task, latest.get(&session_id).and_then(Option::as_ref))
                || runtime
                    .active_turn_id
                    .is_some_and(|id| task.turn_id.is_some_and(|turn| turn != id)))
        {
            continue;
        }
        let status = match task.status {
            // A waiting task without its pending gate cannot be resolved in the UI.
            // The gate statuses are added below from the snapshot itself.
            TaskStatus::WaitingApproval | TaskStatus::WaitingAnswer => None,
            TaskStatus::Failed => Some(AttentionStatus::Failed),
            TaskStatus::Interrupted => Some(AttentionStatus::Interrupted),
            TaskStatus::Partial => Some(AttentionStatus::Partial),
            _ => None,
        };
        for status in status
            .into_iter()
            .chain(gates.get(&task.id).into_iter().flatten().copied())
        {
            let entry = sessions
                .entry(session_id)
                .or_insert_with(|| WebAttentionSession {
                    session_id,
                    title: safe_title(digest),
                    active_turn_id: runtime.active_turn_id,
                    reasons: Vec::new(),
                });
            let failed = matches!(
                status,
                AttentionStatus::Failed | AttentionStatus::Interrupted | AttentionStatus::Partial
            );
            entry.reasons.push(WebAttentionReason {
                status,
                failure_domain: failed
                    .then_some(task.failure_domain)
                    .flatten()
                    .map(failure_domain_name),
                exit_code: failed.then_some(task.exit_code).flatten(),
            });
        }
    }
    let mut sessions = sessions.into_values().collect::<Vec<_>>();
    for session in &mut sessions {
        session.reasons.sort();
        session.reasons.dedup();
    }
    sessions.sort_by(|left, right| {
        left.reasons[0]
            .status
            .cmp(&right.reasons[0].status)
            .then_with(|| {
                right
                    .active_turn_id
                    .is_some()
                    .cmp(&left.active_turn_id.is_some())
            })
            .then_with(|| left.session_id.cmp(&right.session_id))
    });
    sessions
}

#[cfg(test)]
mod tests;
