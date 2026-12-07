use super::{
    RuntimeWorkspace, WORKSPACE_SCHEMA, WorkspaceAccess, canonical_directory, normalize_name, now,
};
use crate::daemon::child_sessions::replace_state_file;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uuid::Uuid;

const CATALOG_SCHEMA: u32 = 1;
const CATALOG_FILE: &str = "project-catalog.json";
const ENABLED_FILE: &str = "project-catalog.enabled";
const ENABLED_MARKER: &[u8] = b"willdeep-project-catalog-v1\n";
const CANDIDATE_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_CANDIDATES: usize = 128;

type ProjectResult<T> = std::result::Result<T, ProjectError>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RuntimeProject {
    pub id: Uuid,
    pub name: String,
    pub revision: u64,
    pub folders: Vec<RuntimeWorkspace>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct FolderCandidate {
    pub candidate_id: Uuid,
    pub path: PathBuf,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub implicit_project_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum ProjectFolder {
    Workspace { workspace_id: Uuid },
    Candidate { candidate_id: Uuid },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveProject {
    pub name: String,
    pub revision: u64,
    pub operation_id: Uuid,
    pub folders: Vec<ProjectFolder>,
    pub confirm_delete: bool,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProjectError {
    #[error("project or operation ID is invalid")]
    InvalidId,
    #[error("project name is empty or too long")]
    InvalidName,
    #[error("the folder path could not be resolved and identified as a directory")]
    InvalidDirectory(#[source] anyhow::Error),
    #[error("the folder has changed; select and confirm it again")]
    DirectoryChanged,
    #[error("folder confirmation is missing or expired; select the folder again")]
    CandidateExpired,
    #[error("the folder already belongs to project {project_id}; remove it there first")]
    FolderOwned { project_id: Uuid },
    #[error("the same folder appears more than once")]
    DuplicateFolder,
    #[error("project has changed; reload it before saving")]
    RevisionConflict,
    #[error("this operation ID was already used for a different request")]
    OperationConflict,
    #[error("project does not exist")]
    NotFound,
    #[error("the selected folder is no longer registered in this project")]
    MemberNotFound,
    #[error("a new project must contain at least one folder")]
    EmptyProject,
    #[error("removing the last folder requires confirmation to delete the project")]
    DeleteConfirmationRequired,
    #[error("project storage is unavailable")]
    Other(#[from] anyhow::Error),
}

#[derive(Clone, Serialize, Deserialize)]
struct Snapshot {
    schema: u32,
    active_id: Option<Uuid>,
    projects: BTreeMap<Uuid, ProjectRecord>,
    managed: BTreeMap<Uuid, ManagedWorkspace>,
    hidden: BTreeSet<PathBuf>,
    deleted: BTreeSet<Uuid>,
    receipts: BTreeMap<Uuid, SaveReceipt>,
}

#[derive(Clone, Serialize, Deserialize)]
struct ProjectRecord {
    name: String,
    revision: u64,
    members: Vec<MemberGrant>,
}

#[derive(Clone, Serialize, Deserialize)]
struct MemberGrant {
    workspace_id: Uuid,
    root: PathBuf,
    identity: DirectoryIdentity,
    managed: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct ManagedWorkspace {
    workspace: RuntimeWorkspace,
    identity: DirectoryIdentity,
    // Preserve the original selection paths for execution entry points that still receive them.
    aliases: BTreeSet<PathBuf>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SaveReceipt {
    fingerprint: [u8; 32],
    project: Option<RuntimeProject>,
}

struct PendingCandidate {
    candidate: FolderCandidate,
    source: PathBuf,
    identity: DirectoryIdentity,
    issued_at: Instant,
}

/// One catalog per workspace registry, serialized by the owning WorkspaceStore lock.
pub(crate) struct ProjectCatalog {
    path: PathBuf,
    enabled: bool,
    state: Snapshot,
    candidates: VecDeque<PendingCandidate>,
}

impl ProjectCatalog {
    pub(crate) fn open(workspace_file: &Path) -> Result<Self> {
        let path = std::path::absolute(workspace_file)?.with_file_name(CATALOG_FILE);
        let marker_path = path.with_file_name(ENABLED_FILE);
        let marker = read_regular_file(&marker_path)?;
        if let Some(marker) = &marker {
            ensure!(
                marker == ENABLED_MARKER,
                "invalid project catalog enable marker"
            );
        }
        let (state, enabled) = match read_regular_file(&path)? {
            Some(data) => {
                let state: Snapshot =
                    serde_json::from_slice(&data).context("parse project catalog")?;
                state.validate()?;
                if marker.is_none() {
                    // Recover an interruption between publishing the empty catalog and its marker.
                    sync_parent(&path)?;
                    replace_file(&marker_path, ENABLED_MARKER)?;
                    sync_parent(&marker_path)?;
                }
                (state, true)
            }
            None if marker.is_some() => bail!("enabled project catalog is missing"),
            None => (Snapshot::empty(), false),
        };
        Ok(Self {
            path,
            enabled,
            state,
            candidates: VecDeque::new(),
        })
    }

    pub(crate) fn list(&self, legacy: &[RuntimeWorkspace]) -> Vec<RuntimeProject> {
        let mut projects: Vec<_> = self
            .state
            .projects
            .iter()
            .map(|(&id, record)| self.state.project(id, record, legacy))
            .chain(
                legacy
                    .iter()
                    .filter(|workspace| self.is_implicit(workspace))
                    .map(|workspace| RuntimeProject {
                        id: workspace.id,
                        name: workspace.name.clone(),
                        revision: 0,
                        folders: vec![self.state.report_workspace(workspace)],
                    }),
            )
            .collect();
        projects.sort_by(|left, right| {
            let active =
                |project: &RuntimeProject| project.folders.iter().any(|member| member.active);
            active(right)
                .cmp(&active(left))
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                .then_with(|| left.id.cmp(&right.id))
        });
        projects
    }

    pub(crate) fn prepare(
        &mut self,
        path: &Path,
        legacy: &[RuntimeWorkspace],
    ) -> ProjectResult<FolderCandidate> {
        let (source, root, identity) = (|| -> Result<_> {
            ensure!(!path.as_os_str().is_empty(), "folder path is empty");
            let source = std::path::absolute(path)?;
            let (root, identity) = inspect_directory(&source)?;
            ensure!(
                source.to_str().is_some() && root.to_str().is_some(),
                "folder path is not UTF-8"
            );
            Ok((source, root, identity))
        })()
        .map_err(ProjectError::InvalidDirectory)?;
        self.state.check_managed_alias(&source, &root)?;
        let registered = legacy.iter().find(|workspace| workspace.root == root);
        let name = match self.state.managed_at_root(&root) {
            Some(entry) => entry.workspace.name.clone(),
            None => match registered {
                Some(workspace) => workspace.name.clone(),
                None => normalize_name(None, &root).map_err(|_| ProjectError::InvalidName)?,
            },
        };
        let candidate = FolderCandidate {
            candidate_id: Uuid::new_v4(),
            path: root,
            name,
            implicit_project_name: registered
                .filter(|entry| self.is_implicit(entry))
                .map(|entry| entry.name.clone()),
        };
        let issued_at = Instant::now();
        self.candidates
            .retain(|entry| issued_at.duration_since(entry.issued_at) < CANDIDATE_TTL);
        if self.candidates.len() == MAX_CANDIDATES {
            self.candidates.pop_front();
        }
        self.candidates.push_back(PendingCandidate {
            candidate: candidate.clone(),
            source,
            identity,
            issued_at,
        });
        Ok(candidate)
    }

    pub(crate) fn save(
        &mut self,
        id: Uuid,
        request: SaveProject,
        legacy: &[RuntimeWorkspace],
    ) -> ProjectResult<Option<RuntimeProject>> {
        if id.is_nil() || request.operation_id.is_nil() {
            return Err(ProjectError::InvalidId);
        }
        let payload = serde_json::to_vec(&(id, &request)).context("encode project save request")?;
        let fingerprint = Sha256::digest(payload).into();
        if let Some(receipt) = self.state.receipts.get(&request.operation_id) {
            if receipt.fingerprint != fingerprint {
                return Err(ProjectError::OperationConflict);
            }
            // A previous rename can be visible even if syncing its directory failed.
            sync_parent(&self.path)?;
            return Ok(receipt.project.clone());
        }

        let current = self.state.projects.get(&id);
        let registered = legacy.iter().find(|workspace| workspace.id == id);
        let implicit = registered.filter(|workspace| self.is_implicit(workspace));
        if self.state.deleted.contains(&id)
            || (current.is_none() && implicit.is_none() && registered.is_some())
        {
            return Err(ProjectError::NotFound);
        }
        if request.revision != current.map_or(0, |record| record.revision) {
            return Err(ProjectError::RevisionConflict);
        }

        let mut next = self.state.clone();
        let mut changed_paths = BTreeSet::new();
        let project = if request.folders.is_empty() {
            if current.is_none() && implicit.is_none() {
                return Err(ProjectError::EmptyProject);
            }
            if !request.confirm_delete {
                return Err(ProjectError::DeleteConfirmationRequired);
            }
            next.projects.remove(&id);
            next.deleted.insert(id);
            if let Some(workspace) = implicit {
                changed_paths.insert(workspace.root.clone());
                next.hidden.insert(workspace.root.clone());
            }
            None
        } else {
            let name = normalize_name(Some(request.name), Path::new(""))
                .map_err(|_| ProjectError::InvalidName)?;
            let mut members: Vec<MemberGrant> = Vec::new();
            for folder in request.folders {
                let grant = match folder {
                    ProjectFolder::Workspace { workspace_id } => {
                        if let Some(grant) = current.and_then(|record| record.member(workspace_id))
                        {
                            self.state.check_member(grant, legacy)?;
                            grant.clone()
                        } else if let Some(workspace) =
                            implicit.filter(|workspace| workspace.id == workspace_id)
                        {
                            let identity = exact_identity(&workspace.root)?;
                            MemberGrant {
                                workspace_id,
                                root: workspace.root.clone(),
                                identity,
                                managed: false,
                            }
                        } else {
                            return Err(ProjectError::MemberNotFound);
                        }
                    }
                    ProjectFolder::Candidate { candidate_id } => {
                        let entry = self
                            .candidates
                            .iter()
                            .find(|entry| {
                                entry.candidate.candidate_id == candidate_id
                                    && entry.issued_at.elapsed() < CANDIDATE_TTL
                            })
                            .ok_or(ProjectError::CandidateExpired)?;
                        let (root, identity) = inspect_directory(&entry.source)
                            .map_err(|_| ProjectError::DirectoryChanged)?;
                        if root != entry.candidate.path || identity != entry.identity {
                            return Err(ProjectError::DirectoryChanged);
                        }
                        next.check_managed_alias(&entry.source, &root)?;
                        changed_paths.insert(root.clone());
                        next.confirm_candidate(entry, root, identity, legacy)?
                    }
                };
                if let Some(project_id) = self.state.owner(&grant).filter(|owner| *owner != id) {
                    return Err(ProjectError::FolderOwned { project_id });
                }
                if members.iter().any(|member| member.same_folder(&grant)) {
                    return Err(ProjectError::DuplicateFolder);
                }
                members.push(grant);
            }
            let revision = request
                .revision
                .checked_add(1)
                .context("project revision overflow")?;
            let record = ProjectRecord {
                name,
                revision,
                members,
            };
            let project = next.project(id, &record, legacy);
            next.projects.insert(id, record);
            Some(project)
        };

        if let Some(workspace) = implicit {
            if !project.as_ref().is_some_and(|project| {
                project
                    .folders
                    .iter()
                    .any(|member| member.id == workspace.id)
            }) {
                changed_paths.insert(workspace.root.clone());
                next.hidden.insert(workspace.root.clone());
            }
        }
        if let Some(current) = current {
            for removed in &current.members {
                let retained = next.projects.get(&id).is_some_and(|record| {
                    record
                        .members
                        .iter()
                        .any(|grant| grant.root == removed.root)
                });
                if !retained {
                    changed_paths.insert(removed.root.clone());
                    next.hidden.insert(removed.root.clone());
                }
            }
        }
        next.receipts.insert(
            request.operation_id,
            SaveReceipt {
                fingerprint,
                project: project.clone(),
            },
        );
        self.commit(next, &changed_paths)?;
        Ok(project)
    }

    pub(crate) fn managed_workspaces(&self) -> impl Iterator<Item = &RuntimeWorkspace> {
        self.state.managed.values().map(|entry| &entry.workspace)
    }

    /// Check the supplied path before a caller discards its original spelling by canonicalizing it.
    /// A path without a managed grant remains on the existing legacy path.
    pub(crate) fn validate_root(&self, root: &Path) -> Result<()> {
        if self.state.managed.is_empty() {
            return Ok(());
        }
        let source = std::path::absolute(root).context("resolve workspace root")?;
        if let Some(entry) = self.state.managed_at_source(&source) {
            let (canonical, identity) =
                inspect_directory(&source).map_err(|_| ProjectError::DirectoryChanged)?;
            ensure!(
                entry.workspace.root == canonical && entry.identity == identity,
                ProjectError::DirectoryChanged
            );
        } else if let Ok(canonical) = canonical_directory(&source) {
            if let Some(entry) = self.state.managed_at_root(&canonical) {
                ensure!(
                    exact_identity(&canonical)? == entry.identity,
                    ProjectError::DirectoryChanged
                );
            } else if let Ok(identity) = DirectoryIdentity::read(&canonical) {
                ensure!(
                    !self
                        .state
                        .managed
                        .values()
                        .any(|entry| entry.identity == identity),
                    ProjectError::DirectoryChanged
                );
            }
        }
        Ok(())
    }

    pub(crate) fn validate_member(
        &self,
        project_id: Uuid,
        workspace_id: Uuid,
        legacy: &[RuntimeWorkspace],
    ) -> ProjectResult<RuntimeWorkspace> {
        if let Some(project) = self.state.projects.get(&project_id) {
            let grant = project
                .member(workspace_id)
                .ok_or(ProjectError::MemberNotFound)?;
            return self
                .state
                .check_member(grant, legacy)
                .map(|workspace| self.state.report_workspace(workspace));
        }
        if workspace_id != project_id {
            return Err(ProjectError::MemberNotFound);
        }
        let workspace = legacy
            .iter()
            .find(|workspace| workspace.id == workspace_id && self.is_implicit(workspace))
            .ok_or(ProjectError::MemberNotFound)?;
        Ok(self.state.report_workspace(workspace))
    }

    pub(crate) fn update_managed(&mut self, mut replacement: RuntimeWorkspace) -> Result<()> {
        let mut next = self.state.clone();
        let entry = next
            .managed
            .get_mut(&replacement.id)
            .context("managed workspace is not registered")?;
        ensure!(
            entry.workspace.root == replacement.root && replacement.schema == WORKSPACE_SCHEMA,
            "managed workspace identity cannot be changed by a metadata update"
        );
        replacement.active = next.active_id == Some(replacement.id);
        entry.workspace = replacement;
        self.commit(next, &BTreeSet::new())
    }

    pub(crate) fn active_id(&self) -> Option<Uuid> {
        self.state.active_id
    }

    pub(crate) fn set_active(&mut self, id: Uuid) -> Result<()> {
        ensure!(!id.is_nil(), "invalid active workspace ID");
        let mut next = self.state.clone();
        next.active_id = Some(id);
        for entry in next.managed.values_mut() {
            entry.workspace.active = entry.workspace.id == id;
        }
        self.commit(next, &BTreeSet::new())
    }

    pub(crate) fn is_hidden(&self, root: &Path) -> bool {
        self.state.hidden.contains(root)
            || (!self.state.hidden.is_empty()
                && canonical_directory(root)
                    .is_ok_and(|canonical| self.state.hidden.contains(&canonical)))
    }

    fn is_implicit(&self, workspace: &RuntimeWorkspace) -> bool {
        !self.state.projects.contains_key(&workspace.id)
            && !self.state.deleted.contains(&workspace.id)
            && self.state.managed_at_root(&workspace.root).is_none()
            && !self.is_hidden(&workspace.root)
            && !self.state.projects.values().any(|project| {
                project.members.iter().any(|member| {
                    member.workspace_id == workspace.id || member.root == workspace.root
                })
            })
    }

    fn commit(&mut self, next: Snapshot, changed_paths: &BTreeSet<PathBuf>) -> Result<()> {
        let data = serde_json::to_vec(&next).context("serialize project catalog")?;
        if !self.enabled {
            ensure_directory(parent_dir(&self.path)?)?;
            let initial =
                serde_json::to_vec(&self.state).context("serialize initial project catalog")?;
            replace_file(&self.path, &initial)?;
            sync_parent(&self.path)?;
            let marker_path = self.path.with_file_name(ENABLED_FILE);
            replace_file(&marker_path, ENABLED_MARKER)?;
            sync_parent(&marker_path)?;
            self.enabled = true;
        } else {
            let _ = fs::symlink_metadata(&self.path)
                .context("enabled project catalog is unavailable")?;
        }
        replace_file(&self.path, &data)?;
        self.state = next;
        self.candidates
            .retain(|entry| !changed_paths.contains(&entry.candidate.path));
        sync_parent(&self.path)
    }
}

impl Snapshot {
    fn empty() -> Self {
        Self {
            schema: CATALOG_SCHEMA,
            active_id: None,
            projects: BTreeMap::new(),
            managed: BTreeMap::new(),
            hidden: BTreeSet::new(),
            deleted: BTreeSet::new(),
            receipts: BTreeMap::new(),
        }
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == CATALOG_SCHEMA,
            "unsupported project catalog schema {}",
            self.schema
        );
        let mut managed_roots = BTreeSet::new();
        for (id, entry) in &self.managed {
            ensure!(
                !id.is_nil()
                    && *id == entry.workspace.id
                    && entry.workspace.schema == WORKSPACE_SCHEMA
                    && entry.workspace.root.is_absolute()
                    && managed_roots.insert(&entry.workspace.root)
                    && entry.aliases.iter().all(|alias| alias.is_absolute()),
                "invalid managed workspace record"
            );
        }
        let mut roots = BTreeSet::new();
        let mut workspace_ids = BTreeSet::new();
        let mut identities = BTreeSet::new();
        for (id, record) in &self.projects {
            ensure!(
                !id.is_nil()
                    && !self.deleted.contains(id)
                    && record.revision > 0
                    && !record.members.is_empty(),
                "invalid explicit project record"
            );
            for grant in &record.members {
                ensure!(
                    !grant.workspace_id.is_nil()
                        && grant.root.is_absolute()
                        && roots.insert(&grant.root)
                        && workspace_ids.insert(grant.workspace_id)
                        && identities.insert(&grant.identity),
                    "duplicate or invalid project grant"
                );
                if grant.managed {
                    let entry = self
                        .managed
                        .get(&grant.workspace_id)
                        .context("managed project member has no workspace record")?;
                    ensure!(
                        entry.workspace.root == grant.root && entry.identity == grant.identity,
                        "managed workspace and project grants differ"
                    );
                } else {
                    ensure!(
                        !self.managed.contains_key(&grant.workspace_id)
                            && !managed_roots.contains(&grant.root),
                        "legacy grant overlaps a managed workspace"
                    );
                }
            }
        }
        ensure!(
            self.hidden.iter().all(|root| root.is_absolute()),
            "invalid hidden project root"
        );
        Ok(())
    }

    fn managed_at_root(&self, root: &Path) -> Option<&ManagedWorkspace> {
        self.managed
            .values()
            .find(|entry| entry.workspace.root == root)
    }

    fn managed_at_source(&self, source: &Path) -> Option<&ManagedWorkspace> {
        self.managed.values().find(|entry| {
            same_source_path(source, &entry.workspace.root)
                || entry
                    .aliases
                    .iter()
                    .any(|alias| same_source_path(source, alias))
        })
    }

    fn check_managed_alias(&self, source: &Path, root: &Path) -> ProjectResult<()> {
        if self
            .managed_at_source(source)
            .is_some_and(|entry| entry.workspace.root != root)
        {
            return Err(ProjectError::DirectoryChanged);
        }
        Ok(())
    }

    fn confirm_candidate(
        &mut self,
        entry: &PendingCandidate,
        root: PathBuf,
        identity: DirectoryIdentity,
        legacy: &[RuntimeWorkspace],
    ) -> ProjectResult<MemberGrant> {
        if let Some(workspace_id) = self.managed_at_root(&root).map(|entry| entry.workspace.id) {
            let managed = self
                .managed
                .get_mut(&workspace_id)
                .ok_or(ProjectError::MemberNotFound)?;
            managed.identity = identity.clone();
            if entry.source != root {
                managed.aliases.insert(entry.source.clone());
            }
            return Ok(MemberGrant {
                workspace_id,
                root,
                identity,
                managed: true,
            });
        }
        if self
            .managed
            .values()
            .any(|managed| managed.identity == identity)
        {
            // An alternate canonical spelling must not acquire a second workspace grant.
            return Err(ProjectError::DuplicateFolder);
        }
        if let Some(workspace) = legacy.iter().find(|workspace| workspace.root == root) {
            return Ok(MemberGrant {
                workspace_id: workspace.id,
                root,
                identity,
                managed: false,
            });
        }
        let workspace_id = Uuid::new_v4();
        if self.active_id.is_none() && !legacy.iter().any(|workspace| workspace.active) {
            self.active_id = Some(workspace_id);
        }
        let timestamp = now();
        let workspace = RuntimeWorkspace {
            schema: WORKSPACE_SCHEMA,
            id: workspace_id,
            name: entry.candidate.name.clone(),
            root: root.clone(),
            access: WorkspaceAccess::Smart,
            approval_mode_configured: false,
            provider_profile: None,
            skills: Vec::new(),
            mcp_servers: Vec::new(),
            created_at: timestamp,
            updated_at: timestamp,
            active: self.active_id == Some(workspace_id),
        };
        let aliases = (entry.source != root)
            .then(|| entry.source.clone())
            .into_iter()
            .collect();
        self.managed.insert(
            workspace_id,
            ManagedWorkspace {
                workspace,
                identity: identity.clone(),
                aliases,
            },
        );
        Ok(MemberGrant {
            workspace_id,
            root,
            identity,
            managed: true,
        })
    }

    fn owner(&self, grant: &MemberGrant) -> Option<Uuid> {
        self.projects.iter().find_map(|(&id, record)| {
            record
                .members
                .iter()
                .any(|member| member.same_folder(grant))
                .then_some(id)
        })
    }

    fn workspace<'a>(
        &'a self,
        grant: &MemberGrant,
        legacy: &'a [RuntimeWorkspace],
    ) -> Option<&'a RuntimeWorkspace> {
        let workspace = if grant.managed {
            &self.managed.get(&grant.workspace_id)?.workspace
        } else {
            legacy
                .iter()
                .find(|workspace| workspace.id == grant.workspace_id)?
        };
        (workspace.root == grant.root).then_some(workspace)
    }

    fn report_workspace(&self, workspace: &RuntimeWorkspace) -> RuntimeWorkspace {
        let mut workspace = workspace.clone();
        if let Some(active) = self.active_id {
            workspace.active = workspace.id == active;
        }
        workspace
    }

    fn check_member<'a>(
        &'a self,
        grant: &MemberGrant,
        legacy: &'a [RuntimeWorkspace],
    ) -> ProjectResult<&'a RuntimeWorkspace> {
        let workspace = self
            .workspace(grant, legacy)
            .ok_or(ProjectError::MemberNotFound)?;
        if exact_identity(&grant.root)? != grant.identity
            || (grant.managed
                && self
                    .managed
                    .get(&grant.workspace_id)
                    .is_none_or(|entry| entry.identity != grant.identity))
        {
            return Err(ProjectError::DirectoryChanged);
        }
        Ok(workspace)
    }

    fn project(
        &self,
        id: Uuid,
        record: &ProjectRecord,
        legacy: &[RuntimeWorkspace],
    ) -> RuntimeProject {
        RuntimeProject {
            id,
            name: record.name.clone(),
            revision: record.revision,
            folders: record
                .members
                .iter()
                .filter_map(|member| self.workspace(member, legacy))
                .map(|workspace| self.report_workspace(workspace))
                .collect(),
        }
    }
}

impl ProjectRecord {
    fn member(&self, workspace_id: Uuid) -> Option<&MemberGrant> {
        self.members
            .iter()
            .find(|member| member.workspace_id == workspace_id)
    }
}

impl MemberGrant {
    fn same_folder(&self, other: &Self) -> bool {
        self.workspace_id == other.workspace_id
            || self.root == other.root
            || self.identity == other.identity
    }
}

fn exact_identity(root: &Path) -> ProjectResult<DirectoryIdentity> {
    let (canonical, identity) =
        inspect_directory(root).map_err(|_| ProjectError::DirectoryChanged)?;
    if canonical != root {
        return Err(ProjectError::DirectoryChanged);
    }
    Ok(identity)
}

fn inspect_directory(path: &Path) -> Result<(PathBuf, DirectoryIdentity)> {
    let root = canonical_directory(path)?;
    let identity = DirectoryIdentity::read(&root)?;
    ensure!(
        canonical_directory(path)? == root,
        "folder resolution changed while reading identity"
    );
    Ok((root, identity))
}

#[cfg(not(windows))]
fn same_source_path(left: &Path, right: &Path) -> bool {
    left == right
}

#[cfg(windows)]
fn same_source_path(left: &Path, right: &Path) -> bool {
    // A Runtime endpoint may receive either a DOS path or the canonical verbatim spelling.
    // This comparison detects a previously known source; execution still requires exact
    // agreement with the stored canonical path and file ID.
    fn without_verbatim(path: &Path) -> Option<String> {
        let path = path.to_str()?;
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            return Some(format!(r"\\{unc}"));
        }
        Some(path.strip_prefix(r"\\?\").unwrap_or(path).to_owned())
    }
    left == right
        || without_verbatim(left)
            .zip(without_verbatim(right))
            .is_some_and(|(left, right)| {
                Path::new(&left) == Path::new(&right) || left.eq_ignore_ascii_case(&right)
            })
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "platform", rename_all = "snake_case")]
enum DirectoryIdentity {
    Unix {
        device: u64,
        inode: u64,
        created: Option<(bool, u64, u32)>,
    },
    Windows {
        volume: u64,
        file_id: [u8; 16],
        created: u64,
    },
}

impl DirectoryIdentity {
    #[cfg(unix)]
    fn read(root: &Path) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        use std::time::UNIX_EPOCH;
        let metadata = fs::symlink_metadata(root).context("read canonical directory metadata")?;
        ensure!(
            metadata.is_dir() && metadata.ino() != 0,
            "cannot identify the canonical directory"
        );
        let created = metadata.created().ok().map(|created| {
            let (before_epoch, duration) = match created.duration_since(UNIX_EPOCH) {
                Ok(duration) => (false, duration),
                Err(error) => (true, error.duration()),
            };
            (before_epoch, duration.as_secs(), duration.subsec_nanos())
        });
        Ok(Self::Unix {
            device: metadata.dev(),
            inode: metadata.ino(),
            created,
        })
    }

    #[cfg(windows)]
    fn read(root: &Path) -> Result<Self> {
        use std::ffi::c_void;
        use std::mem::{MaybeUninit, size_of};
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use std::os::windows::io::AsRawHandle;

        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        const FILE_ID_INFO_CLASS: i32 = 18;

        #[repr(C)]
        struct FileIdInfo {
            volume_serial_number: u64,
            file_id: [u8; 16],
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetFileInformationByHandleEx(
                handle: *mut c_void,
                class: i32,
                buffer: *mut c_void,
                size: u32,
            ) -> i32;
        }

        let handle = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(root)
            .context("open canonical directory for identity")?;
        let metadata = handle
            .metadata()
            .context("read canonical directory metadata")?;
        ensure!(
            metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "cannot identify the canonical directory"
        );
        let mut info = MaybeUninit::<FileIdInfo>::uninit();
        // The open handle remains live and the writable buffer matches FILE_ID_INFO's ABI.
        let success = unsafe {
            GetFileInformationByHandleEx(
                handle.as_raw_handle(),
                FILE_ID_INFO_CLASS,
                info.as_mut_ptr().cast(),
                size_of::<FileIdInfo>() as u32,
            )
        };
        if success == 0 {
            return Err(io::Error::last_os_error()).context("read canonical directory file ID");
        }
        // On success Windows initialized the complete FILE_ID_INFO buffer.
        let info = unsafe { info.assume_init() };
        ensure!(
            info.file_id != [0; 16],
            "canonical directory file ID is unavailable"
        );
        Ok(Self::Windows {
            volume: info.volume_serial_number,
            file_id: info.file_id,
            created: metadata.creation_time(),
        })
    }

    #[cfg(not(any(unix, windows)))]
    fn read(_root: &Path) -> Result<Self> {
        bail!("canonical directory identities are unsupported on this platform")
    }
}

fn read_regular_file(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file(),
                "invalid project catalog file {}",
                path.display()
            );
            fs::read(path)
                .with_context(|| format!("read {}", path.display()))
                .map(Some)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

fn parent_dir(path: &Path) -> Result<&Path> {
    path.parent()
        .context("project catalog path has no parent directory")
}

fn ensure_directory(path: &Path) -> Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    ensure_directory(parent_dir(path)?)?;
    fs::create_dir_all(path)
        .with_context(|| format!("create project catalog directory {}", path.display()))?;
    sync_parent(path)
}

fn replace_file(path: &Path, content: &[u8]) -> Result<()> {
    let temporary = path.with_file_name(format!(".project-catalog-{}.tmp", Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .with_context(|| format!("create temporary file for {}", path.display()))?;
    let result = file.write_all(content).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| replace_state_file(&temporary, path));
    if let Err(error) = result {
        if let Err(cleanup) = fs::remove_file(&temporary) {
            if cleanup.kind() != io::ErrorKind::NotFound {
                return Err(error).with_context(|| {
                    format!(
                        "write {}; temporary file cleanup failed: {cleanup}",
                        path.display()
                    )
                });
            }
        }
        return Err(error).with_context(|| format!("write {} atomically", path.display()));
    }
    Ok(())
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<()> {
    let parent = parent_dir(path)?;
    fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .with_context(|| format!("sync project catalog directory {}", parent.display()))
}

#[cfg(not(unix))]
fn sync_parent(_path: &Path) -> Result<()> {
    // On Windows replace_state_file performs the rename with MOVEFILE_WRITE_THROUGH.
    Ok(())
}

#[cfg(test)]
mod tests;
