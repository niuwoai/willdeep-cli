//! Complete conversations have at most two delegation edges. Only a delegated
//! writable first-level worktree may issue a second, read-only delegation.
use super::*;

pub(super) const MAX_CHILD_DEPTH: usize = 2;

pub(super) fn ensure_child_workspace_mode(
    source: &RuntimeSession,
    mode: ChildSessionWorkspaceMode,
) -> Result<()> {
    anyhow::ensure!(
        source.parent_session_id.is_none() || mode == ChildSessionWorkspaceMode::SharedReadOnly,
        "Grandchild Sessions must share the immediate parent's workspace in read-only mode"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChildLineage {
    pub root: Uuid,
    pub depth: usize,
    pub may_delegate: bool,
}

impl ChildLineage {
    /// Takeover revokes the incoming link. Reports on still-delegated outgoing links can settle.
    pub(crate) fn receives_child_reports(self, read_only: bool) -> bool {
        self.depth == 1 && !read_only
    }
}

impl Ledger {
    pub(super) fn incoming_link(&self, id: Uuid) -> Result<Option<&ChildSessionLink>> {
        let mut links = self
            .links
            .values()
            .filter(|link| link.child_session_id == id);
        let first = links.next();
        anyhow::ensure!(
            links.next().is_none(),
            "Session has conflicting child links"
        );
        Ok(first)
    }

    pub(in crate::daemon) fn lineage(&self, id: Uuid) -> Result<ChildLineage> {
        let mut current = id;
        let mut depth = 0;
        let mut writable = false;
        // Detached/taken-over links still count towards depth and the family.
        let mut visited = HashSet::from([id]);
        while let Some(link) = self.incoming_link(current)? {
            depth += 1;
            anyhow::ensure!(
                depth <= MAX_CHILD_DEPTH && visited.insert(link.parent_session_id),
                "invalid child Session lineage"
            );
            if depth == 1 {
                writable = link.workspace_mode == ChildSessionWorkspaceMode::Worktree
                    && link.control_state == ChildSessionControlState::Delegated;
            }
            current = link.parent_session_id;
        }
        Ok(ChildLineage {
            root: current,
            depth,
            may_delegate: depth == 0 || (depth == 1 && writable),
        })
    }

    pub(super) fn checked_parent(&self, session: &RuntimeSession) -> Result<ChildLineage> {
        let incoming = self.incoming_link(session.id)?;
        anyhow::ensure!(
            incoming.map(|link| link.parent_session_id) == session.parent_session_id,
            "parent Session disagrees with its durable child link"
        );
        let lineage = self.lineage(session.id)?;
        anyhow::ensure!(
            lineage.may_delegate && !session.delegation_read_only,
            "only root Sessions and delegated writable first-level Sessions may delegate; grandchildren and read-only Sessions cannot delegate further"
        );
        if let Some(link) = incoming {
            anyhow::ensure!(
                link.worktree
                    .as_ref()
                    .is_some_and(|worktree| !worktree.base_commit.is_empty()
                        && Path::new(&worktree.path) == session.workspace)
                    && session.workspace.join(".git").exists(),
                "parent worktree must be prepared before starting a grandchild Session"
            );
        }
        Ok(lineage)
    }
}

pub(crate) fn persisted_lineage(
    home: &Path,
    session: Uuid,
    direct_parent: Uuid,
) -> Result<ChildLineage> {
    ChildStore::new(home).transaction(|ledger| {
        // Older local fixtures may have Session ancestry without a link. They
        // retain their former direct-family accounting, with no new authority.
        match ledger.incoming_link(session)? {
            None => Ok(ChildLineage {
                root: direct_parent,
                depth: 1,
                may_delegate: false,
            }),
            Some(link) => {
                anyhow::ensure!(
                    link.parent_session_id == direct_parent,
                    "session ancestry disagrees with the durable child link"
                );
                ledger.lineage(session)
            }
        }
    })
}

/// The catalog-backed root of a cross-project child, revalidated now. Web
/// workspace allowlists use it to attribute the child to the target project
/// instead of the parent's project.
pub(crate) fn persisted_target_root(
    home: &Path,
    child: Uuid,
) -> Result<Option<std::path::PathBuf>> {
    Ok(persisted_target_roots(home)?.remove(&child))
}

/// Batch form for session listings: read the ledger once, then resolve only
/// the links that actually carry a cross-project target.
pub(crate) fn persisted_target_roots(
    home: &Path,
) -> Result<std::collections::HashMap<Uuid, std::path::PathBuf>> {
    let links = ChildStore::new(home).persisted_links()?;
    let mut roots = std::collections::HashMap::new();
    for link in links {
        if link.target_workspace_id.is_none() {
            continue;
        }
        let (Some(project_id), Some(workspace_id)) =
            (link.target_project_id, link.target_workspace_id)
        else {
            continue;
        };
        let Ok(target) =
            crate::daemon::local_authorized_project_target(home, project_id, workspace_id)
        else {
            // A revoked target stays hidden rather than falling back to its
            // parent's project.
            continue;
        };
        roots.insert(link.child_session_id, target.root);
    }
    Ok(roots)
}
