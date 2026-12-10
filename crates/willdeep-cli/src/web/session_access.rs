use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use willdeep_core::{Session, SessionStore};

use super::{FileStamp, WebError, WebState, workspace_allowed};

/// 文件指纹没变时直接返回缓存的工作区。
pub(super) fn cached_session_workspace(
    cache: &std::sync::Mutex<HashMap<uuid::Uuid, (FileStamp, PathBuf)>>,
    session_id: uuid::Uuid,
    stamp: FileStamp,
) -> Option<PathBuf> {
    cache
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&session_id)
        .filter(|(cached, _)| *cached == stamp)
        .map(|(_, workspace)| workspace.clone())
}

/// 指纹对不上（或还没有）时读会话、记下新的归属。`load` 失败返回 `None`，
/// 不写缓存——下一次请求再试，而不是把一次瞬时的读失败记成永久拒绝。
pub(super) fn remember_session_workspace(
    cache: &std::sync::Mutex<HashMap<uuid::Uuid, (FileStamp, PathBuf)>>,
    session_id: uuid::Uuid,
    stamp: FileStamp,
    load: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    let workspace = load()?;
    cache
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(session_id, (stamp, workspace.clone()));
    Some(workspace)
}

/// Resolve the original project for at most two durable delegation edges.
/// Every out-of-project path must be Runtime-owned or the immediate parent's
/// workspace. A broken or cyclic chain never grants access.
pub(super) fn delegated_project_workspace(
    home: &std::path::Path,
    mut id: uuid::Uuid,
    mut workspace: PathBuf,
    mut parent: Option<uuid::Uuid>,
    mut lookup: impl FnMut(uuid::Uuid) -> Option<(PathBuf, Option<uuid::Uuid>)>,
) -> Option<PathBuf> {
    let mut visited = std::collections::HashSet::from([id]);
    for _ in 0..2 {
        let ancestor = parent?;
        if !visited.insert(ancestor) {
            return None;
        }
        let (ancestor_workspace, next) = lookup(ancestor)?;
        let worktree = home.join("worktrees/children").join(id.to_string());
        if workspace != ancestor_workspace && workspace != worktree {
            return None;
        }
        if next.is_none() {
            return Some(ancestor_workspace);
        }
        id = ancestor;
        workspace = ancestor_workspace;
        parent = next;
    }
    None
}

pub(super) fn project_for_session(home: &std::path::Path, session: &Session) -> Option<PathBuf> {
    let store = SessionStore::new(home);
    // A cross-project child belongs to its authorized target project, not to
    // the parent's project. A grandchild inherits the same target through its
    // ancestry. An unreadable ledger fails closed instead of falling back to
    // the parent's project.
    if session.parent_session_id.is_some() {
        let targets = crate::daemon::child_session_target_roots(home).ok()?;
        let mut ancestor = Some(session.id);
        for _ in 0..3 {
            let Some(id) = ancestor else { break };
            if let Some(target) = targets.get(&id) {
                return Some(target.clone());
            }
            ancestor = store.load(id).ok().and_then(|item| item.parent_session_id);
        }
    }
    delegated_project_workspace(
        home,
        session.id,
        session.workspace.clone(),
        session.parent_session_id,
        |id| {
            store
                .load(id)
                .ok()
                .map(|parent| (parent.workspace, parent.parent_session_id))
        },
    )
}

/// 会话必须属于白名单里的工作区，否则一律拒绝。
///
/// 与会话详情同一条门：浏览器端没有应用层鉴权，能看到什么完全由这份白名单
/// 决定，事件不该是例外。
///
/// 这条路径被前端每两秒轮询一次。归属只取决于会话的工作区，而工作区写进
/// 会话文件后基本不变，所以按文件指纹缓存：文件没变就不再整读会话。
pub(super) async fn authorized_event_session(
    state: &Arc<WebState>,
    session_id: uuid::Uuid,
) -> Result<(), WebError> {
    let not_found = || WebError::bad_request("session was not found");
    let path = SessionStore::new(&state.home).path(session_id);
    let metadata = std::fs::metadata(&path).map_err(|_| not_found())?;
    let stamp = FileStamp::of(&metadata);
    let cached = cached_session_workspace(&state.session_workspaces, session_id, stamp);
    let workspace = match cached {
        Some(workspace) => workspace,
        None => {
            // 整读会话是贵的（长会话几 MB），别堵在 tokio worker 上。
            let home = state.home.clone();
            let cache = Arc::clone(&state.session_workspaces);
            tokio::task::spawn_blocking(move || {
                remember_session_workspace(&cache, session_id, stamp, || {
                    SessionStore::new(&home)
                        .load(session_id)
                        .map(|session| session.workspace)
                        .ok()
                })
            })
            .await
            .map_err(|error| WebError::internal(error.to_string()))?
            .ok_or_else(not_found)?
        }
    };
    if workspace_allowed(state, &workspace).await? {
        return Ok(());
    }
    // A delegated writable child lives in a runtime-owned worktree outside the
    // project allowlist. It is reachable only when its parent Session's
    // workspace is allowed; the child still cannot widen that policy.
    let home = state.home.clone();
    let project = tokio::task::spawn_blocking(move || {
        SessionStore::new(&home)
            .load(session_id)
            .ok()
            .and_then(|session| project_for_session(&home, &session))
    })
    .await
    .map_err(|error| WebError::internal(error.to_string()))?;
    if let Some(project) = project
        && workspace_allowed(state, &project).await?
    {
        return Ok(());
    }
    Err(WebError::bad_request(
        "session workspace is not in the server allowlist",
    ))
}

/// A delegated child may live in a Runtime-owned worktree outside the project
/// allowlist. It is reachable only when its parent Session's workspace is in
/// the allowlist; the child never widens that policy by itself.
pub(super) async fn session_workspace_allowed(
    state: &WebState,
    session: &Session,
) -> Result<bool, WebError> {
    if workspace_allowed(state, &session.workspace).await? {
        return Ok(true);
    }
    let Some(project) = project_for_session(&state.home, session) else {
        return Ok(false);
    };
    workspace_allowed(state, &project).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use uuid::Uuid;

    #[test]
    fn delegated_project_denies_foreign_paths_cycles_and_third_edges() {
        let home = Path::new("/fixture/runtime");
        let root = Uuid::from_u128(1);
        let child = Uuid::from_u128(2);
        let leaf = Uuid::from_u128(3);
        let third = Uuid::from_u128(4);
        let project = PathBuf::from("/fixture/project");
        let worktree = home.join("worktrees/children").join(child.to_string());
        let mut nodes = HashMap::from([
            (root, (project.clone(), None)),
            (child, (worktree.clone(), Some(root))),
            (leaf, (worktree.clone(), Some(child))),
        ]);
        let resolve = |id, workspace, parent, entries: &HashMap<_, _>| {
            delegated_project_workspace(home, id, workspace, Some(parent), |id| {
                entries.get(&id).cloned()
            })
        };
        assert_eq!(
            resolve(leaf, worktree.clone(), child, &nodes),
            Some(project.clone())
        );
        assert!(resolve(leaf, PathBuf::from("/fixture/foreign"), child, &nodes).is_none());
        assert!(resolve(third, worktree.clone(), leaf, &nodes).is_none());
        nodes.insert(root, (project, Some(leaf)));
        assert!(resolve(leaf, worktree, child, &nodes).is_none());
    }
}
