use super::*;

pub(crate) mod project_catalog;

use project_catalog::{FolderCandidate, ProjectCatalog, ProjectError, RuntimeProject, SaveProject};

const WORKSPACE_SCHEMA: u32 = 1;
const MAX_WORKSPACE_NAME_CHARS: usize = 120;
/// 档位语义的版本。`1`（字段缺省）时 `workspace_write` 与 `smart` 是同一套
/// 判定；`2` 起两者分开；`3` 调整默认行为但保留已显式选择的档位。
const ACCESS_SEMANTICS: u32 = 3;

fn legacy_approval_mode_configured() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceAccess {
    ReadOnly,
    Strict,
    #[default]
    Smart,
    WorkspaceWrite,
    FullAccess,
}

impl WorkspaceAccess {
    pub(crate) fn approval_mode(self) -> willdeep_core::ApprovalMode {
        use willdeep_core::ApprovalMode;
        match self {
            Self::ReadOnly => ApprovalMode::ReadOnly,
            Self::Strict => ApprovalMode::Strict,
            Self::Smart => ApprovalMode::Smart,
            Self::WorkspaceWrite => ApprovalMode::WorkspaceAccess,
            Self::FullAccess => ApprovalMode::FullAccess,
        }
    }

    /// Web 接口与 Runtime 协议里的拼写（snake_case）。
    pub(crate) fn wire_name(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Strict => "strict",
            Self::Smart => "smart",
            Self::WorkspaceWrite => "workspace_write",
            Self::FullAccess => "full_access",
        }
    }

    pub(crate) fn from_approval_mode(mode: willdeep_core::ApprovalMode) -> Self {
        use willdeep_core::ApprovalMode;
        match mode {
            ApprovalMode::ReadOnly => Self::ReadOnly,
            ApprovalMode::Strict => Self::Strict,
            ApprovalMode::Smart => Self::Smart,
            ApprovalMode::WorkspaceAccess => Self::WorkspaceWrite,
            ApprovalMode::FullAccess => Self::FullAccess,
        }
    }

    /// 会话档位与工作区策略合成这一轮实际生效的档位。`read_only` 工作区是
    /// 硬上限：客户端不能替一个只读工作区自报可写。其余情况以会话里用户刚选
    /// 的档位为准——它和工作区策略出自同一个本机用户，而且更晚。
    pub(crate) fn with_session_override(self, session: Option<Self>) -> Self {
        match (self, session) {
            (Self::ReadOnly, _) | (_, None) => self,
            (_, Some(session)) => session,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RuntimeWorkspace {
    pub schema: u32,
    pub id: uuid::Uuid,
    pub name: String,
    pub root: PathBuf,
    pub access: WorkspaceAccess,
    /// UI onboarding only; approval continues to depend solely on `access`.
    #[serde(default = "legacy_approval_mode_configured")]
    pub approval_mode_configured: bool,
    pub provider_profile: Option<String>,
    pub skills: Vec<String>,
    pub mcp_servers: Vec<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub active: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RegisterWorkspace {
    pub root: PathBuf,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub access: WorkspaceAccess,
    #[serde(default)]
    pub provider_profile: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub mcp_servers: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct EnsureWorkspace {
    pub root: PathBuf,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedWorkspaces {
    schema: u32,
    /// 缺省即旧语义。不升 `schema`：升了之后旧版 Runtime 会拒绝整个注册表，
    /// 回滚版本就起不来。
    #[serde(default)]
    access_semantics: u32,
    active_id: Option<uuid::Uuid>,
    items: Vec<RuntimeWorkspace>,
}

pub(super) struct WorkspaceStore {
    path: PathBuf,
    state: Mutex<PersistedWorkspaces>,
    // When both stores are needed, take the legacy lock first. Project saves
    // may reference legacy rows, but never write to the legacy file.
    projects: Mutex<ProjectCatalog>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkspaceApprovalError {
    #[error("this workspace is read-only; the approval mode cannot override it")]
    Conflict,
    #[error("full access requires explicit confirmation")]
    FullAccessNeedsConfirmation,
    #[error("workspace is not registered")]
    NotFound,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl WorkspaceStore {
    pub fn open(path: PathBuf) -> Result<Self> {
        let state = if path.exists() {
            let content = std::fs::read(&path)
                .with_context(|| format!("read Workspace registry {}", path.display()))?;
            let mut state: PersistedWorkspaces = serde_json::from_slice(&content)
                .with_context(|| format!("parse Workspace registry {}", path.display()))?;
            if state.schema != WORKSPACE_SCHEMA {
                bail!("unsupported Workspace registry schema {}", state.schema);
            }
            if migrate_access_semantics(&mut state) {
                persist(&path, &state)?;
            }
            state
        } else {
            PersistedWorkspaces {
                schema: WORKSPACE_SCHEMA,
                access_semantics: ACCESS_SEMANTICS,
                ..PersistedWorkspaces::default()
            }
        };
        let projects = ProjectCatalog::open(&path)?;
        Ok(Self {
            path,
            state: Mutex::new(state),
            projects: Mutex::new(projects),
        })
    }

    pub fn list(&self) -> Result<Vec<RuntimeWorkspace>> {
        let state = self.lock()?;
        let projects = self.lock_projects()?;
        let mut items = state.items.clone();
        items.extend(projects.managed_workspaces().cloned());
        let active = active_workspace(&state, &projects);
        mark_active(&mut items, active);
        items.sort_by(|left, right| {
            right
                .active
                .cmp(&left.active)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
        Ok(items)
    }

    pub fn get(&self, id: uuid::Uuid) -> Result<Option<RuntimeWorkspace>> {
        let state = self.lock()?;
        let projects = self.lock_projects()?;
        let mut item = state
            .items
            .iter()
            .chain(projects.managed_workspaces())
            .find(|item| item.id == id)
            .cloned();
        if let Some(item) = item.as_mut() {
            item.active = active_workspace(&state, &projects) == Some(id);
        }
        Ok(item)
    }

    pub fn register(&self, request: RegisterWorkspace) -> Result<(RuntimeWorkspace, bool)> {
        let mut state = self.lock()?;
        let mut projects = self.lock_projects()?;
        projects.validate_root(&request.root)?;
        let root = canonical_directory(&request.root)?;
        projects.validate_root(&root)?;
        let name = normalize_name(request.name, &root)?;
        let provider_profile = normalize_optional(request.provider_profile);
        let skills = normalize_names(request.skills, "Skill")?;
        let mcp_servers = normalize_names(request.mcp_servers, "MCP server")?;
        let timestamp = now();
        let active_id = active_workspace(&state, &projects);
        let managed = projects
            .managed_workspaces()
            .find(|item| item.root == root)
            .cloned();
        if let Some(mut existing) = managed {
            existing.name = name;
            existing.access = request.access;
            existing.approval_mode_configured = true;
            existing.provider_profile = provider_profile;
            existing.skills = skills;
            existing.mcp_servers = mcp_servers;
            existing.updated_at = timestamp;
            existing.active = active_id == Some(existing.id);
            projects.update_managed(existing.clone())?;
            return Ok((existing, false));
        }
        if let Some(index) = state.items.iter().position(|item| item.root == root) {
            let id = state.items[index].id;
            let active = active_id == Some(id);
            {
                let existing = &mut state.items[index];
                existing.name = name;
                existing.access = request.access;
                existing.approval_mode_configured = true;
                existing.provider_profile = provider_profile;
                existing.skills = skills;
                existing.mcp_servers = mcp_servers;
                existing.updated_at = timestamp;
                existing.active = active;
            }
            persist(&self.path, &state)?;
            return Ok((state.items[index].clone(), false));
        }
        let id = uuid::Uuid::new_v4();
        if state.active_id.is_none() {
            state.active_id = Some(id);
        }
        let item = RuntimeWorkspace {
            schema: WORKSPACE_SCHEMA,
            id,
            name,
            root,
            access: request.access,
            approval_mode_configured: true,
            provider_profile,
            skills,
            mcp_servers,
            created_at: timestamp,
            updated_at: timestamp,
            active: state.active_id == Some(id),
        };
        state.items.push(item.clone());
        persist(&self.path, &state)?;
        Ok((item, true))
    }

    pub fn ensure_registered(&self, root: &Path) -> Result<RuntimeWorkspace> {
        let mut state = self.lock()?;
        let projects = self.lock_projects()?;
        projects.validate_root(root)?;
        let root = canonical_directory(root)?;
        projects.validate_root(&root)?;
        if let Some(mut item) = state
            .items
            .iter()
            .chain(projects.managed_workspaces())
            .find(|item| item.root == root)
            .cloned()
        {
            item.active = active_workspace(&state, &projects) == Some(item.id);
            return Ok(item);
        }
        let timestamp = now();
        let id = uuid::Uuid::new_v4();
        if state.active_id.is_none() {
            state.active_id = Some(id);
        }
        let item = RuntimeWorkspace {
            schema: WORKSPACE_SCHEMA,
            id,
            name: normalize_name(None, &root)?,
            root,
            access: WorkspaceAccess::Smart,
            approval_mode_configured: false,
            provider_profile: None,
            skills: Vec::new(),
            mcp_servers: Vec::new(),
            created_at: timestamp,
            updated_at: timestamp,
            active: state.active_id == Some(id),
        };
        state.items.push(item.clone());
        persist(&self.path, &state)?;
        Ok(item)
    }

    pub fn set_approval_mode(
        &self,
        root: &Path,
        mode: willdeep_runtime_protocol::WorkspaceApprovalMode,
        confirm_full_access: bool,
    ) -> std::result::Result<RuntimeWorkspace, WorkspaceApprovalError> {
        let mut state = self.lock()?;
        let mut projects = self.lock_projects()?;
        projects.validate_root(root)?;
        let root = canonical_directory(root)?;
        projects.validate_root(&root)?;
        let managed = projects
            .managed_workspaces()
            .find(|item| item.root == root)
            .cloned();
        let legacy = state.items.iter().position(|item| item.root == root);
        let existing = managed
            .as_ref()
            .or_else(|| legacy.map(|index| &state.items[index]))
            .ok_or(WorkspaceApprovalError::NotFound)?;
        if existing.access == WorkspaceAccess::ReadOnly {
            return Err(WorkspaceApprovalError::Conflict);
        }
        if mode == willdeep_runtime_protocol::WorkspaceApprovalMode::FullAccess
            && !confirm_full_access
        {
            return Err(WorkspaceApprovalError::FullAccessNeedsConfirmation);
        }

        let access = match mode {
            willdeep_runtime_protocol::WorkspaceApprovalMode::Strict => WorkspaceAccess::Strict,
            willdeep_runtime_protocol::WorkspaceApprovalMode::Smart => WorkspaceAccess::Smart,
            willdeep_runtime_protocol::WorkspaceApprovalMode::WorkspaceWrite => {
                WorkspaceAccess::WorkspaceWrite
            }
            willdeep_runtime_protocol::WorkspaceApprovalMode::FullAccess => {
                WorkspaceAccess::FullAccess
            }
        };
        let mut updated = existing.clone();
        updated.active = active_workspace(&state, &projects) == Some(updated.id);
        updated.access = access;
        updated.approval_mode_configured = true;
        updated.updated_at = now();
        if let Some(index) = legacy.filter(|_| managed.is_none()) {
            let mut updated_state = (*state).clone();
            updated_state.items[index] = updated.clone();
            persist(&self.path, &updated_state)?;
            *state = updated_state;
        } else {
            projects.update_managed(updated.clone())?;
        }
        Ok(updated)
    }

    pub fn activate(&self, id: uuid::Uuid) -> Result<Option<RuntimeWorkspace>> {
        let mut state = self.lock()?;
        let mut projects = self.lock_projects()?;
        let legacy = state.items.iter().position(|item| item.id == id);
        let Some(mut item) = legacy.map(|index| state.items[index].clone()).or_else(|| {
            projects
                .managed_workspaces()
                .find(|item| item.id == id)
                .cloned()
        }) else {
            return Ok(None);
        };
        projects.validate_root(&item.root)?;
        item.active = true;
        if let Some(index) = legacy.filter(|_| projects.active_id().is_none()) {
            state.active_id = Some(id);
            item.updated_at = now();
            state.items[index] = item.clone();
            persist(&self.path, &state)?;
        } else {
            projects.set_active(id)?;
        }
        Ok(Some(item))
    }

    pub fn remove(&self, id: uuid::Uuid) -> Result<Option<RuntimeWorkspace>> {
        let mut state = self.lock()?;
        let projects = self.lock_projects()?;
        anyhow::ensure!(
            !projects.managed_workspaces().any(|item| item.id == id),
            "project-managed Workspace registration is retained for session history; edit its project membership instead"
        );
        let Some(index) = state.items.iter().position(|item| item.id == id) else {
            return Ok(None);
        };
        let item = state.items.remove(index);
        if state.active_id == Some(id) {
            state.active_id = state.items.first().map(|item| item.id);
        }
        persist(&self.path, &state)?;
        Ok(Some(item))
    }

    pub fn projects(&self) -> Result<Vec<RuntimeProject>> {
        let state = self.lock()?;
        let projects = self.lock_projects()?;
        let active = active_workspace(&state, &projects);
        let mut items = projects.list(&state.items);
        for project in &mut items {
            mark_active(&mut project.folders, active);
        }
        Ok(items)
    }

    pub fn prepare_project_folder(
        &self,
        root: &Path,
    ) -> std::result::Result<FolderCandidate, ProjectError> {
        let state = self.lock()?;
        self.lock_projects()?.prepare(root, &state.items)
    }

    pub fn save_project(
        &self,
        id: uuid::Uuid,
        request: SaveProject,
    ) -> std::result::Result<Option<RuntimeProject>, ProjectError> {
        let state = self.lock()?;
        self.lock_projects()?.save(id, request, &state.items)
    }

    pub fn project_member(
        &self,
        project: uuid::Uuid,
        workspace: uuid::Uuid,
    ) -> std::result::Result<RuntimeWorkspace, ProjectError> {
        let state = self.lock()?;
        self.lock_projects()?
            .validate_member(project, workspace, &state.items)
    }

    pub fn validate_project_root(&self, root: &Path) -> Result<()> {
        self.lock_projects()?.validate_root(root)
    }

    /// Resolve an explicitly registered project folder. Implicit legacy
    /// workspaces and managed roots outside a saved project are not part of the
    /// cross-project trust set, so a model can only address what a person saved.
    pub(crate) fn authorized_project_target(
        &self,
        project_id: uuid::Uuid,
        workspace_id: uuid::Uuid,
    ) -> Result<RuntimeWorkspace> {
        let project = self
            .projects()?
            .into_iter()
            .find(|project| project.id == project_id && project.revision > 0)
            .context("target project is not an explicitly registered project")?;
        let folder = project
            .folders
            .into_iter()
            .find(|folder| folder.id == workspace_id)
            .context("target folder is not a member of that project")?;
        let validated = self
            .project_member(project_id, workspace_id)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        anyhow::ensure!(
            validated.root == folder.root,
            "target project folder changed; reload the project catalog"
        );
        Ok(validated)
    }

    /// Git project keys of every folder in an explicitly registered project.
    /// Linked worktrees resolve to the same key as their main repository.
    pub(crate) fn authorized_project_keys(&self) -> Result<std::collections::BTreeSet<PathBuf>> {
        let mut keys = std::collections::BTreeSet::new();
        for project in self
            .projects()?
            .into_iter()
            .filter(|project| project.revision > 0)
        {
            for folder in project.folders {
                // A removed or unreadable folder is simply not addressable;
                // it must not break discovery for the remaining projects.
                if let Ok(key) = willdeep_core::peer_sessions::project_key(&folder.root) {
                    keys.insert(key);
                }
            }
        }
        Ok(keys)
    }

    fn lock_projects(&self) -> Result<std::sync::MutexGuard<'_, ProjectCatalog>> {
        self.projects
            .lock()
            .map_err(|_| anyhow::anyhow!("Project catalog lock poisoned"))
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, PersistedWorkspaces>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("Workspace registry lock poisoned"))
    }
}

fn active_workspace(state: &PersistedWorkspaces, projects: &ProjectCatalog) -> Option<uuid::Uuid> {
    projects
        .active_id()
        .filter(|id| {
            state
                .items
                .iter()
                .chain(projects.managed_workspaces())
                .any(|item| item.id == *id)
        })
        .or(state.active_id)
        .or_else(|| projects.managed_workspaces().next().map(|item| item.id))
}

/// A short, human-readable label for an authorized project root. It is never a
/// filesystem enumeration: the input always comes from the project catalog.
pub(crate) fn path_summary(home: &Path, root: &Path) -> String {
    if let Ok(relative) = root.strip_prefix(home) {
        let relative = relative.to_string_lossy();
        return if relative.is_empty() {
            "~".to_owned()
        } else {
            format!("~/{relative}")
        };
    }
    let parts = root
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let tail = parts
        .iter()
        .rev()
        .take(3)
        .rev()
        .cloned()
        .collect::<Vec<_>>();
    format!("…/{}", tail.join("/"))
}

/// Local Harness entries need the same fail-closed check as daemon tasks. This
/// reads only the host-owned catalog, never configuration from the candidate root.
pub(crate) fn validate_local_project_root(home: &Path, root: &Path) -> Result<()> {
    ProjectCatalog::open(&home.join("runtime").join("workspaces.json"))?.validate_root(root)
}

/// Local Harness entries (explicit user opens) resolve a cross-project child
/// target through the same explicit-project check as the Daemon.
pub(crate) fn local_authorized_project_target(
    home: &Path,
    project_id: uuid::Uuid,
    workspace_id: uuid::Uuid,
) -> Result<RuntimeWorkspace> {
    WorkspaceStore::open(home.join("runtime").join("workspaces.json"))?
        .authorized_project_target(project_id, workspace_id)
}

/// Local tool layer: the Git project keys of explicitly saved projects. Used
/// only to decide whether a coordination note crosses a trust boundary.
pub(crate) fn local_authorized_project_keys(
    home: &Path,
) -> Result<std::collections::BTreeSet<PathBuf>> {
    WorkspaceStore::open(home.join("runtime").join("workspaces.json"))?.authorized_project_keys()
}

pub(super) async fn list_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    state
        .workspaces
        .list()
        .map(Json)
        .map(IntoResponse::into_response)
        .map_err(|error| {
            eprintln!("list Runtime Workspaces: {error:#}");
            StatusCode::INTERNAL_SERVER_ERROR
        })
}

pub(super) async fn register_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(request): Json<RegisterWorkspace>,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    let (workspace, created) = state.workspaces.register(request).map_err(|error| {
        eprintln!("register Runtime Workspace: {error:#}");
        StatusCode::BAD_REQUEST
    })?;
    state
        .events
        .append(
            if created {
                "workspace.registered"
            } else {
                "workspace.updated"
            },
            format!(
                "workspace_id={} root={}",
                workspace.id,
                workspace.root.display()
            ),
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok((
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(workspace),
    )
        .into_response())
}

pub(super) async fn ensure_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(request): Json<EnsureWorkspace>,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    state
        .workspaces
        .ensure_registered(&request.root)
        .map(Json)
        .map(IntoResponse::into_response)
        .map_err(|error| {
            eprintln!("ensure Runtime Workspace: {error:#}");
            StatusCode::BAD_REQUEST
        })
}

pub(super) async fn get_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<uuid::Uuid>,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    state
        .workspaces
        .get(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(Json)
        .map(IntoResponse::into_response)
        .ok_or(StatusCode::NOT_FOUND)
}

pub(super) async fn activate_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<uuid::Uuid>,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    let workspace = state
        .workspaces
        .activate(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    state
        .events
        .append(
            "workspace.activated",
            format!(
                "workspace_id={} root={}",
                workspace.id,
                workspace.root.display()
            ),
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(workspace).into_response())
}

pub(super) async fn remove_handler(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<uuid::Uuid>,
) -> Result<Response, StatusCode> {
    authorize(&state, &headers)?;
    let workspace = state
        .workspaces
        .remove(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    state
        .events
        .append(
            "workspace.removed",
            format!(
                "workspace_id={} root={}",
                workspace.id,
                workspace.root.display()
            ),
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(super) async fn register_cli(
    home: &Path,
    root: PathBuf,
    name: Option<String>,
    access: WorkspaceAccess,
    provider_profile: Option<String>,
    skills: Vec<String>,
    mcp_servers: Vec<String>,
) -> Result<()> {
    let state = ensure_running(home).await?;
    let response = runtime_client(&state)?
        .register_workspace(
            &willdeep_runtime_protocol::RegisterWorkspaceParams {
                root: root.to_string_lossy().into_owned(),
                name,
                access: public_access(access),
                provider_profile,
                skills,
                mcp_servers,
            },
            uuid::Uuid::new_v4(),
        )
        .await?;
    print_workspace(&local_workspace(workspace_data(response)?));
    Ok(())
}

pub(super) async fn list_cli(home: &Path) -> Result<()> {
    let state = require_running(home).await?;
    let workspaces = workspace_data(runtime_client(&state)?.workspaces().await?)?;
    for workspace in workspaces.into_iter().map(local_workspace) {
        print_workspace(&workspace);
    }
    Ok(())
}

pub(super) async fn resolve_cli_root(home: &Path, root: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(root) = root {
        return root
            .canonicalize()
            .with_context(|| format!("invalid Workspace root: {}", root.display()));
    }
    let state = ensure_running(home).await?;
    let workspaces = workspace_data(runtime_client(&state)?.workspaces().await?)?;
    if let Some(active) = workspaces
        .into_iter()
        .map(local_workspace)
        .find(|workspace| workspace.active)
    {
        return Ok(active.root);
    }
    std::env::current_dir()?.canonicalize().map_err(Into::into)
}

pub(super) async fn activate_cli(home: &Path, id: uuid::Uuid) -> Result<()> {
    let state = ensure_running(home).await?;
    let response = runtime_client(&state)?
        .activate_workspace(id, uuid::Uuid::new_v4())
        .await?;
    print_workspace(&local_workspace(workspace_data(response)?));
    Ok(())
}

pub(crate) async fn remote_workspaces(home: &Path) -> Result<Vec<RuntimeWorkspace>> {
    let state = require_running(home).await?;
    let response = runtime_client(&state)?.workspaces().await?;
    workspace_data(response).map(|items| items.into_iter().map(local_workspace).collect())
}

pub(crate) async fn ensure_remote_workspace(home: &Path, root: &Path) -> Result<RuntimeWorkspace> {
    let state = ensure_running(home).await?;
    let response = runtime_client(&state)?
        .ensure_workspace(
            &willdeep_runtime_protocol::WorkspaceEnsureParams {
                root: root.to_string_lossy().into_owned(),
            },
            uuid::Uuid::new_v4(),
        )
        .await?;
    workspace_data(response).map(local_workspace)
}

/// Re-probe workspace Git verification state through Runtime's read-only control API.
pub(crate) async fn remote_workspace_verification_status(
    home: &Path,
    workspace_id: uuid::Uuid,
) -> Result<serde_json::Value> {
    let state = ensure_running(home).await?;
    let client = runtime_client(&state)?;
    let response = client
        .call::<_, serde_json::Value>(
            "workspace.verification_status",
            &willdeep_runtime_protocol::IdParams { id: workspace_id },
            Some(uuid::Uuid::new_v4()),
        )
        .await?;
    match response {
        willdeep_runtime_protocol::ApiResponse::Ok { data, .. } => Ok(data),
        willdeep_runtime_protocol::ApiResponse::Error { error, .. } => {
            anyhow::bail!("{}", error.message)
        }
    }
}

/// Persist a human selection through Runtime's atomic workspace-policy operation.
/// The onboarding marker never grants permissions or changes session overrides.
pub(crate) async fn set_remote_workspace_approval_mode(
    home: &Path,
    root: &Path,
    mode: willdeep_core::ApprovalMode,
    confirm_full_access: bool,
) -> std::result::Result<RuntimeWorkspace, WorkspaceApprovalError> {
    let approval_mode = match mode {
        willdeep_core::ApprovalMode::Strict => {
            willdeep_runtime_protocol::WorkspaceApprovalMode::Strict
        }
        willdeep_core::ApprovalMode::Smart => {
            willdeep_runtime_protocol::WorkspaceApprovalMode::Smart
        }
        willdeep_core::ApprovalMode::WorkspaceAccess => {
            willdeep_runtime_protocol::WorkspaceApprovalMode::WorkspaceWrite
        }
        willdeep_core::ApprovalMode::FullAccess => {
            willdeep_runtime_protocol::WorkspaceApprovalMode::FullAccess
        }
        willdeep_core::ApprovalMode::ReadOnly => {
            return Err(WorkspaceApprovalError::Other(anyhow::anyhow!(
                "read_only is a workspace policy, not an approval mode"
            )));
        }
    };
    let state = ensure_running(home)
        .await
        .map_err(WorkspaceApprovalError::Other)?;
    let client = runtime_client(&state).map_err(WorkspaceApprovalError::Other)?;
    let response = client
        .set_workspace_approval_mode(
            &willdeep_runtime_protocol::SetWorkspaceApprovalModeParams {
                root: root.to_string_lossy().into_owned(),
                approval_mode,
                confirm_full_access,
            },
            uuid::Uuid::new_v4(),
        )
        .await
        .map_err(|error| WorkspaceApprovalError::Other(error.into()))?;
    match response {
        willdeep_runtime_protocol::ApiResponse::Ok { data, .. } => Ok(local_workspace(data)),
        willdeep_runtime_protocol::ApiResponse::Error { error, .. } => match error.code {
            willdeep_runtime_protocol::ErrorCode::Conflict => Err(WorkspaceApprovalError::Conflict),
            willdeep_runtime_protocol::ErrorCode::InvalidRequest => {
                Err(WorkspaceApprovalError::FullAccessNeedsConfirmation)
            }
            willdeep_runtime_protocol::ErrorCode::NotFound => Err(WorkspaceApprovalError::NotFound),
            _ => Err(WorkspaceApprovalError::Other(anyhow::anyhow!(
                "Runtime Workspace API error: {}",
                error.message
            ))),
        },
    }
}

pub(crate) async fn activate_remote_workspace(
    home: &Path,
    id: uuid::Uuid,
) -> Result<RuntimeWorkspace> {
    let state = ensure_running(home).await?;
    let response = runtime_client(&state)?
        .activate_workspace(id, uuid::Uuid::new_v4())
        .await?;
    workspace_data(response).map(local_workspace)
}

pub(crate) fn public_access(access: WorkspaceAccess) -> willdeep_runtime_protocol::WorkspaceAccess {
    use willdeep_runtime_protocol::WorkspaceAccess as Public;
    match access {
        WorkspaceAccess::ReadOnly => Public::ReadOnly,
        WorkspaceAccess::Strict => Public::Strict,
        WorkspaceAccess::Smart => Public::Smart,
        WorkspaceAccess::WorkspaceWrite => Public::WorkspaceWrite,
        WorkspaceAccess::FullAccess => Public::FullAccess,
    }
}

pub(crate) fn local_access(access: willdeep_runtime_protocol::WorkspaceAccess) -> WorkspaceAccess {
    use willdeep_runtime_protocol::WorkspaceAccess as Public;
    match access {
        Public::ReadOnly => WorkspaceAccess::ReadOnly,
        Public::Strict => WorkspaceAccess::Strict,
        Public::Smart => WorkspaceAccess::Smart,
        Public::WorkspaceWrite => WorkspaceAccess::WorkspaceWrite,
        Public::FullAccess => WorkspaceAccess::FullAccess,
    }
}

fn workspace_data<T>(response: willdeep_runtime_protocol::ApiResponse<T>) -> Result<T> {
    match response {
        willdeep_runtime_protocol::ApiResponse::Ok { data, .. } => Ok(data),
        willdeep_runtime_protocol::ApiResponse::Error { error, .. } => {
            bail!("Runtime Workspace API error: {}", error.message)
        }
    }
}

fn local_workspace(workspace: willdeep_runtime_protocol::RuntimeWorkspace) -> RuntimeWorkspace {
    RuntimeWorkspace {
        schema: WORKSPACE_SCHEMA,
        id: workspace.id,
        name: workspace.name,
        root: workspace.root.map(PathBuf::from).unwrap_or_default(),
        access: local_access(workspace.access),
        approval_mode_configured: workspace.approval_mode_configured,
        provider_profile: workspace.provider_profile,
        skills: workspace.skills,
        mcp_servers: workspace.mcp_servers,
        created_at: workspace.created_at,
        updated_at: workspace.updated_at,
        active: workspace.active,
    }
}

pub(super) async fn remove_cli(home: &Path, id: uuid::Uuid, yes: bool) -> Result<()> {
    if !yes {
        bail!("Workspace removal requires --yes; files and Sessions are not deleted");
    }
    let state = ensure_running(home).await?;
    let result = workspace_data(
        runtime_client(&state)?
            .remove_workspace(id, uuid::Uuid::new_v4())
            .await?,
    )?;
    if result.id != id || result.status != willdeep_runtime_protocol::ObjectMutationStatus::Removed
    {
        bail!("Runtime returned an invalid Workspace removal result");
    }
    println!("removed\tworkspace={id}\tfiles=preserved\tsessions=preserved");
    Ok(())
}

fn print_workspace(workspace: &RuntimeWorkspace) {
    println!(
        "{}\t{}\t{}\taccess={:?}\tprofile={}\tskills={}\tmcp={}\t{}",
        workspace.id,
        if workspace.active {
            "active"
        } else {
            "registered"
        },
        workspace.name,
        workspace.access,
        workspace.provider_profile.as_deref().unwrap_or("-"),
        workspace.skills.len(),
        workspace.mcp_servers.len(),
        workspace.root.display()
    );
}

fn canonical_directory(path: &Path) -> Result<PathBuf> {
    let root = path
        .canonicalize()
        .with_context(|| format!("invalid Workspace root: {}", path.display()))?;
    if !root.is_dir() {
        bail!("Workspace root is not a directory: {}", root.display());
    }
    Ok(root)
}

fn normalize_name(name: Option<String>, root: &Path) -> Result<String> {
    let fallback = root
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("workspace");
    let name = name
        .unwrap_or_else(|| fallback.to_owned())
        .trim()
        .to_owned();
    if name.is_empty() {
        bail!("Workspace name must not be empty");
    }
    if name.chars().count() > MAX_WORKSPACE_NAME_CHARS {
        bail!("Workspace name exceeds {MAX_WORKSPACE_NAME_CHARS} characters");
    }
    Ok(name)
}

fn normalize_optional(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let value = value.trim().to_owned();
        (!value.is_empty()).then_some(value)
    })
}

fn normalize_names(values: Vec<String>, label: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    for value in values {
        let value = value.trim().to_owned();
        if value.is_empty() {
            bail!("{label} name must not be empty");
        }
        if !result.contains(&value) {
            result.push(value);
        }
    }
    Ok(result)
}

fn mark_active(items: &mut [RuntimeWorkspace], active_id: Option<uuid::Uuid>) {
    for item in items {
        item.active = active_id == Some(item.id);
    }
}

/// 语义版本 1 的旧注册表把 `workspace_write` 当作 `smart` 别名；只迁移该版本。
/// 版本 2 已区分两档，用户显式选的 `workspace_write` 必须原样保留。
fn migrate_access_semantics(state: &mut PersistedWorkspaces) -> bool {
    if state.access_semantics >= ACCESS_SEMANTICS {
        return false;
    }
    if state.access_semantics < 2 {
        for item in &mut state.items {
            if item.access == WorkspaceAccess::WorkspaceWrite {
                item.access = WorkspaceAccess::Smart;
            }
        }
    }
    state.access_semantics = ACCESS_SEMANTICS;
    true
}

fn persist(path: &Path, state: &PersistedWorkspaces) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_json_atomic(path, state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("willdeep-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn register_update_activate_and_persist_workspaces() {
        let home = temporary_root("workspace-store");
        let first = home.join("first");
        let second = home.join("second");
        let third = home.join("third");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::create_dir_all(&third).unwrap();
        let path = home.join("workspaces.json");
        let store = WorkspaceStore::open(path.clone()).unwrap();
        let (first_item, created) = store
            .register(RegisterWorkspace {
                root: first.clone(),
                name: Some("First".to_owned()),
                access: WorkspaceAccess::ReadOnly,
                provider_profile: Some("review".to_owned()),
                skills: vec!["reader".to_owned(), "reader".to_owned()],
                mcp_servers: vec!["docs".to_owned()],
            })
            .unwrap();
        assert!(created);
        assert!(first_item.active);
        assert_eq!(first_item.skills, vec!["reader"]);
        let (second_item, _) = store
            .register(RegisterWorkspace {
                root: second,
                name: None,
                access: WorkspaceAccess::WorkspaceWrite,
                provider_profile: None,
                skills: Vec::new(),
                mcp_servers: Vec::new(),
            })
            .unwrap();
        assert!(!second_item.active);
        let third_item = store.ensure_registered(&third).unwrap();
        assert_eq!(third_item.access, WorkspaceAccess::Smart);
        assert!(!third_item.approval_mode_configured);
        assert!(first_item.approval_mode_configured);
        assert!(second_item.approval_mode_configured);
        assert!(store.activate(second_item.id).unwrap().unwrap().active);
        drop(store);

        let reopened = WorkspaceStore::open(path).unwrap();
        assert_eq!(
            reopened
                .list()
                .unwrap()
                .into_iter()
                .find(|item| item.active)
                .unwrap()
                .id,
            second_item.id
        );
        assert_eq!(reopened.list().unwrap().len(), 3);
        reopened.remove(second_item.id).unwrap().unwrap();
        assert_eq!(
            reopened
                .list()
                .unwrap()
                .into_iter()
                .find(|item| item.active)
                .unwrap()
                .id,
            first_item.id
        );
    }

    #[test]
    fn legacy_workspace_write_migrates_to_smart_once() {
        let home = temporary_root("workspace-migration");
        let root = home.join("project");
        std::fs::create_dir_all(&root).unwrap();
        let path = home.join("workspaces.json");
        let legacy = serde_json::json!({
            "schema": 1,
            "active_id": null,
            "items": [{
                "schema": 1,
                "id": uuid::Uuid::new_v4(),
                "name": "project",
                "root": root.canonicalize().unwrap(),
                "access": "workspace_write",
                "provider_profile": null,
                "skills": [],
                "mcp_servers": [],
                "created_at": 1,
                "updated_at": 1,
                "active": false
            }]
        });
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

        let store = WorkspaceStore::open(path.clone()).unwrap();
        let item = store.ensure_registered(&root).unwrap();
        assert_eq!(item.access, WorkspaceAccess::Smart);

        // 迁移之后显式选的 workspace_write 是新语义，重开不能再被迁走。
        store
            .register(RegisterWorkspace {
                root: root.clone(),
                name: None,
                access: WorkspaceAccess::WorkspaceWrite,
                provider_profile: None,
                skills: Vec::new(),
                mcp_servers: Vec::new(),
            })
            .unwrap();
        drop(store);
        let reopened = WorkspaceStore::open(path).unwrap();
        assert_eq!(
            reopened.ensure_registered(&root).unwrap().access,
            WorkspaceAccess::WorkspaceWrite
        );
    }

    #[test]
    fn semantic_version_two_preserves_explicit_workspace_write() {
        let mut state = PersistedWorkspaces {
            schema: WORKSPACE_SCHEMA,
            access_semantics: 2,
            active_id: None,
            items: vec![RuntimeWorkspace {
                schema: WORKSPACE_SCHEMA,
                id: uuid::Uuid::new_v4(),
                name: "project".to_owned(),
                root: PathBuf::from("/tmp/project"),
                access: WorkspaceAccess::WorkspaceWrite,
                approval_mode_configured: true,
                provider_profile: None,
                skills: Vec::new(),
                mcp_servers: Vec::new(),
                created_at: 1,
                updated_at: 1,
                active: false,
            }],
        };

        assert!(migrate_access_semantics(&mut state));
        assert_eq!(state.access_semantics, ACCESS_SEMANTICS);
        assert_eq!(state.items[0].access, WorkspaceAccess::WorkspaceWrite);
    }

    #[test]
    fn approval_selection_updates_only_mode_fields_and_preserves_workspace_settings() {
        let home = temporary_root("workspace-approval-selection");
        let root = home.join("project");
        std::fs::create_dir(&root).unwrap();
        let path = home.join("workspaces.json");
        let store = WorkspaceStore::open(path.clone()).unwrap();
        let (initial, created) = store
            .register(RegisterWorkspace {
                root: root.clone(),
                name: Some("Kept name".into()),
                access: WorkspaceAccess::Smart,
                provider_profile: Some("kept-profile".into()),
                skills: vec!["kept-skill".into()],
                mcp_servers: vec!["kept-mcp".into()],
            })
            .unwrap();
        assert!(created);

        let selected = store
            .set_approval_mode(
                &root,
                willdeep_runtime_protocol::WorkspaceApprovalMode::Strict,
                false,
            )
            .unwrap();
        let mut expected = initial;
        expected.access = WorkspaceAccess::Strict;
        expected.approval_mode_configured = true;
        expected.updated_at = selected.updated_at;
        assert_eq!(selected, expected);

        drop(store);
        let reopened = WorkspaceStore::open(path)
            .unwrap()
            .ensure_registered(&root)
            .unwrap();
        assert!(reopened.approval_mode_configured);
        assert_eq!(reopened.access, WorkspaceAccess::Strict);
        assert_eq!(reopened.name, "Kept name");
        assert_eq!(reopened.provider_profile.as_deref(), Some("kept-profile"));
        assert_eq!(reopened.skills, vec!["kept-skill".to_owned()]);
        assert_eq!(reopened.mcp_servers, vec!["kept-mcp".to_owned()]);
    }

    #[test]
    fn failed_approval_persistence_keeps_in_memory_policy_unchanged() {
        let registry_home = temporary_root("workspace-approval-persist-failure-registry");
        let workspace_home = temporary_root("workspace-approval-persist-failure-project");
        let root = workspace_home.join("project");
        std::fs::create_dir(&root).unwrap();
        let path = registry_home.join("workspaces.json");
        let store = WorkspaceStore::open(path.clone()).unwrap();
        let initial = store.ensure_registered(&root).unwrap();

        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&registry_home).unwrap();
        std::fs::write(&registry_home, b"not a directory").unwrap();
        assert!(matches!(
            store.set_approval_mode(
                &root,
                willdeep_runtime_protocol::WorkspaceApprovalMode::FullAccess,
                true,
            ),
            Err(WorkspaceApprovalError::Other(_))
        ));
        assert_eq!(store.get(initial.id).unwrap().unwrap(), initial);

        drop(store);
        std::fs::remove_file(registry_home).unwrap();
        std::fs::remove_dir_all(workspace_home).unwrap();
    }

    #[test]
    fn stale_smart_approval_selection_conflicts_after_admin_sets_read_only() {
        let home = temporary_root("workspace-approval-read-only-race");
        let root = home.join("project");
        std::fs::create_dir(&root).unwrap();
        let store = WorkspaceStore::open(home.join("workspaces.json")).unwrap();
        let approval_snapshot = store.ensure_registered(&root).unwrap();
        assert_eq!(approval_snapshot.access, WorkspaceAccess::Smart);

        let (read_only, created) = store
            .register(RegisterWorkspace {
                root: root.clone(),
                name: Some(approval_snapshot.name.clone()),
                access: WorkspaceAccess::ReadOnly,
                provider_profile: None,
                skills: Vec::new(),
                mcp_servers: Vec::new(),
            })
            .unwrap();
        assert!(!created);
        assert!(matches!(
            store.set_approval_mode(
                &root,
                willdeep_runtime_protocol::WorkspaceApprovalMode::WorkspaceWrite,
                false,
            ),
            Err(WorkspaceApprovalError::Conflict)
        ));
        let final_workspace = store.get(approval_snapshot.id).unwrap().unwrap();
        assert_eq!(final_workspace.access, WorkspaceAccess::ReadOnly);
        assert_eq!(final_workspace, read_only);

        let (admin_updated, created) = store
            .register(RegisterWorkspace {
                root,
                name: Some("Admin change".into()),
                access: WorkspaceAccess::WorkspaceWrite,
                provider_profile: None,
                skills: Vec::new(),
                mcp_servers: Vec::new(),
            })
            .unwrap();
        assert!(!created);
        assert_eq!(admin_updated.access, WorkspaceAccess::WorkspaceWrite);
        assert_eq!(admin_updated.name, "Admin change");
    }

    #[test]
    fn full_access_requires_confirmation_inside_the_store_operation() {
        let home = temporary_root("workspace-approval-confirmation");
        let root = home.join("project");
        std::fs::create_dir(&root).unwrap();
        let store = WorkspaceStore::open(home.join("workspaces.json")).unwrap();
        let initial = store.ensure_registered(&root).unwrap();
        assert!(matches!(
            store.set_approval_mode(
                &root,
                willdeep_runtime_protocol::WorkspaceApprovalMode::FullAccess,
                false,
            ),
            Err(WorkspaceApprovalError::FullAccessNeedsConfirmation)
        ));
        assert_eq!(
            store.get(initial.id).unwrap().unwrap().access,
            WorkspaceAccess::Smart
        );
        assert_eq!(
            store
                .set_approval_mode(
                    &root,
                    willdeep_runtime_protocol::WorkspaceApprovalMode::FullAccess,
                    true,
                )
                .unwrap()
                .access,
            WorkspaceAccess::FullAccess
        );
    }

    #[test]
    fn legacy_workspace_keeps_existing_mode_and_does_not_repeat_onboarding() {
        let home = temporary_root("workspace-approval-legacy");
        let store = WorkspaceStore::open(home.join("workspaces.json")).unwrap();
        let mut item = serde_json::to_value(store.ensure_registered(&home).unwrap()).unwrap();
        item.as_object_mut()
            .unwrap()
            .remove("approval_mode_configured");
        item["access"] = serde_json::json!("full_access");
        let legacy: RuntimeWorkspace = serde_json::from_value(item).unwrap();
        assert!(legacy.approval_mode_configured);
        assert_eq!(legacy.access, WorkspaceAccess::FullAccess);
    }

    #[test]
    fn read_only_workspace_caps_the_session_override() {
        assert_eq!(
            WorkspaceAccess::ReadOnly.with_session_override(Some(WorkspaceAccess::FullAccess)),
            WorkspaceAccess::ReadOnly
        );
        assert_eq!(
            WorkspaceAccess::Smart.with_session_override(Some(WorkspaceAccess::Strict)),
            WorkspaceAccess::Strict
        );
        assert_eq!(
            WorkspaceAccess::WorkspaceWrite.with_session_override(None),
            WorkspaceAccess::WorkspaceWrite
        );
    }

    #[test]
    fn path_summary_never_echoes_an_absolute_path() {
        let home = Path::new("/home/person");
        assert_eq!(
            path_summary(home, Path::new("/home/person/Sites/app")),
            "~/Sites/app"
        );
        let outside = path_summary(home, Path::new("/var/tmp/some/project"));
        assert_eq!(outside, "…/tmp/some/project");
        assert!(!outside.starts_with('/'));
    }
}
