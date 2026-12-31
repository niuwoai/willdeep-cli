//! The daemon resolves a registered folder again at admission and at every
//! authorization check. No request supplies the effective access policy.
use super::{
    ServerState, WorkspaceAccess,
    control_api::{ApiFailure, ApiResult},
    workspace_store::WorkspaceStore,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;
use willdeep_core::provider::safe_error_detail;
use willdeep_runtime_protocol::ApiRequest;

/// Both the Web adapter and local control API accept this closed set of
/// parameters. Only the scheduler can manufacture a scheduled scan.
pub(crate) fn valid_automation_params(operation: &str, fields: &Map<String, Value>) -> bool {
    let number = |key: &str| fields.get(key).and_then(Value::as_u64).is_some();
    let text = |key: &str| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    };
    let id = |key: &str| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| Uuid::try_parse(s).is_ok_and(|id| !id.is_nil()))
    };
    match operation {
        "automation.overview" => fields.is_empty(),
        "automation.add_project" => fields.len() == 1 && text("path"),
        "automation.remove_project" => fields.len() == 1 && id("workspace_id"),
        "automation.save_global" => {
            fields.len() == 1
                && fields
                    .get("skills")
                    .and_then(Value::as_array)
                    .is_some_and(|items| items.iter().all(|item| item.as_str().is_some()))
        }
        "automation.list" | "automation.diagnose" => fields.is_empty(),
        "automation.save" => {
            fields.len() == 1
                && fields
                    .get("config")
                    .is_some_and(|config| config["revision"].is_u64())
        }
        "automation.scan" => {
            number("revision")
                && fields.get("restart").is_some_and(Value::is_boolean)
                && match fields.get("issue_numbers") {
                    None => fields.len() == 2,
                    Some(ids) => {
                        fields.len() == 3
                            && fields["restart"] == false
                            && crate::automations::valid_issue_selection(ids)
                    }
                }
        }
        "automation.cancel_scan" => fields.len() == 1 && id("scan_id"),
        "automation.comment" => {
            fields.len() == 5
                && number("revision")
                && number("number")
                && text("fingerprint")
                && text("base_sha")
                && text("body")
        }
        "automation.reject" | "automation.approve" => {
            let approval = operation == "automation.approve";
            fields.len() == 4 + usize::from(approval)
                && number("revision")
                && number("number")
                && text("fingerprint")
                && text("base_sha")
                && (!approval || fields.get("approval").is_some_and(Value::is_object))
        }
        "automation.cancel"
        | "automation.resume"
        | "automation.check_ci"
        | "automation.takeover"
        | "automation.release" => {
            let restart = operation == "automation.resume"
                && fields.get("restart_builtin") == Some(&Value::Bool(true));
            let guided = operation == "automation.resume" && !restart && text("guidance");
            fields.len() == 3 + usize::from(restart || guided)
                && number("revision")
                && id("run_id")
                && number("generation")
        }
        _ => false,
    }
}

// Explicit projects also carry a persistent directory identity in the project
// catalog. Pin implicit legacy directories for the lifetime of the operation.
fn directory_key(root: &Path) -> Result<impl Eq + use<>> {
    let metadata = root.symlink_metadata()?;
    ensure!(
        metadata.is_dir() && root.canonicalize()? == root,
        "Automation directory changed"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((metadata.dev(), metadata.ino(), metadata.created().ok()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Ok(metadata.creation_time())
    }
}

type Access = Arc<dyn Fn() -> Result<bool> + Send + Sync>;

fn workspace_access(
    store: Arc<WorkspaceStore>,
    root: &Path,
    expected: Option<Uuid>,
) -> Result<(Uuid, Access)> {
    ensure!(root.is_absolute(), "An absolute workspace is required");
    // Managed entries retained solely for historical sessions are not grants.
    let (project, id) = store
        .projects()?
        .into_iter()
        .find_map(|project| {
            project
                .folders
                .iter()
                .find(|folder| {
                    folder.root.as_os_str() == root.as_os_str()
                        && expected.is_none_or(|id| id == folder.id)
                })
                .map(|folder| (project.id, folder.id))
        })
        .context("Automation workspace is no longer registered")?;
    let root = root.to_owned();
    let key = directory_key(&root)?;
    let access = move || {
        let folder = store
            .project_member(project, id)
            .context("Automation workspace access revoked")?;
        ensure!(
            folder.root == root && directory_key(&root)? == key,
            "Automation workspace changed"
        );
        Ok(folder.access != WorkspaceAccess::ReadOnly)
    };
    Ok((id, Arc::new(access)))
}

struct Workspace {
    id: Uuid,
    root: PathBuf,
    access: Access,
    writable: bool,
}

async fn resolve(state: &ServerState, root: PathBuf, expected: Option<Uuid>) -> Result<Workspace> {
    let store = state.workspaces.clone();
    tokio::task::spawn_blocking(move || {
        let (id, access) = workspace_access(store, &root, expected)?;
        let writable = access()?;
        Ok(Workspace {
            id,
            root,
            access,
            writable,
        })
    })
    .await
    .context("Automation workspace validation interrupted")?
}

fn resolve_git_repo_root(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "An absolute directory path is required");
    ensure!(path.is_dir(), "Selected path is not an existing directory");
    let canonical = path
        .canonicalize()
        .context("Cannot access selected directory")?;
    if canonical.join(".git").exists() {
        return Ok(canonical);
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(&canonical)
        .args(["rev-parse", "--show-toplevel"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .context("Cannot run git to verify repository")?;
    ensure!(
        output.status.success(),
        "Selected directory is not a Git repository"
    );
    let toplevel =
        String::from_utf8(output.stdout).context("Git repository path is not valid UTF-8")?;
    let trimmed = toplevel.trim();
    ensure!(
        !trimmed.is_empty(),
        "Selected directory is not a Git repository"
    );
    let root = PathBuf::from(trimmed)
        .canonicalize()
        .context("Cannot resolve Git repository root")?;
    ensure!(root.is_dir(), "Selected directory is not a Git repository");
    Ok(root)
}

fn ensure_project_registered(store: &WorkspaceStore, root: &Path) -> Result<Uuid> {
    if let Some(existing) = store.projects()?.into_iter().find_map(|project| {
        project
            .folders
            .into_iter()
            .find(|folder| folder.root == root)
            .map(|folder| folder.id)
    }) {
        return Ok(existing);
    }
    let candidate = store
        .prepare_project_folder(root)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let saved = store
        .save_project(
            Uuid::new_v4(),
            super::SaveProject {
                operation_id: Uuid::new_v4(),
                name: candidate.name,
                revision: 0,
                confirm_delete: false,
                folders: vec![
                    super::workspace_store::project_catalog::ProjectFolder::Candidate {
                        candidate_id: candidate.candidate_id,
                    },
                ],
            },
        )
        .map_err(|error| anyhow::anyhow!("{error}"))?
        .context("Project registration failed")?;
    saved
        .folders
        .into_iter()
        .find(|folder| folder.root == root)
        .map(|folder| folder.id)
        .context("Registered Git project folder not found")
}

async fn registered_project_folders(
    state: &ServerState,
) -> Result<Vec<(Uuid, PathBuf, String, bool)>> {
    let store = state.workspaces.clone();
    tokio::task::spawn_blocking(move || {
        let projects = store.projects()?;
        let mut seen = std::collections::BTreeSet::new();
        let mut items = Vec::new();
        for project in projects {
            for folder in project.folders {
                if seen.insert(folder.id) {
                    items.push((
                        folder.id,
                        folder.root,
                        folder.name,
                        folder.access != WorkspaceAccess::ReadOnly,
                    ));
                }
            }
        }
        Ok(items)
    })
    .await
    .context("Loading registered workspaces interrupted")?
}

async fn overview_response(state: &ServerState) -> ApiResult {
    let registered = registered_project_folders(state)
        .await
        .map_err(|error| ApiFailure::conflict(safe_error_detail(&error.to_string())))?;
    let home = state.home.clone();
    tokio::task::spawn_blocking(move || crate::automations::overview(&home, &registered))
        .await
        .map_err(|error| ApiFailure::conflict(safe_error_detail(&error.to_string())))?
        .map_err(|error| ApiFailure::conflict(safe_error_detail(&error.to_string())))
}

pub(super) async fn dispatch(state: &ServerState, request: &ApiRequest) -> ApiResult {
    let invalid = || ApiFailure::invalid("Invalid automation request");
    let Value::Object(mut params) = request.params.clone() else {
        return Err(invalid());
    };
    if request.request_id.is_nil() {
        return Err(invalid());
    }
    match request.operation.as_str() {
        "automation.overview" => {
            if !valid_automation_params(&request.operation, &params) {
                return Err(invalid());
            }
            return overview_response(state).await;
        }
        "automation.add_project" => {
            if !valid_automation_params(&request.operation, &params) {
                return Err(invalid());
            }
            let Some(Value::String(raw_path)) = params.remove("path") else {
                return Err(invalid());
            };
            let store = state.workspaces.clone();
            let home = state.home.clone();
            let added = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
                let repo_root = resolve_git_repo_root(Path::new(&raw_path))?;
                let id = ensure_project_registered(&store, &repo_root)?;
                crate::automations::add_project(&home, id, &repo_root)?;
                Ok(repo_root)
            })
            .await
            .map_err(|error| ApiFailure::conflict(safe_error_detail(&error.to_string())))?
            .map_err(|error| ApiFailure::invalid(safe_error_detail(&error.to_string())))?;
            let mut result = overview_response(state).await?;
            result["added_workspace"] = json!(added.to_string_lossy());
            return Ok(result);
        }
        "automation.remove_project" => {
            if !valid_automation_params(&request.operation, &params) {
                return Err(invalid());
            }
            let Some(Value::String(workspace_id)) = params.remove("workspace_id") else {
                return Err(invalid());
            };
            let id = Uuid::try_parse(&workspace_id).map_err(|_| invalid())?;
            let home = state.home.clone();
            tokio::task::spawn_blocking(move || crate::automations::remove_project(&home, id))
                .await
                .map_err(|error| ApiFailure::conflict(safe_error_detail(&error.to_string())))?
                .map_err(|error| ApiFailure::conflict(safe_error_detail(&error.to_string())))?;
            return overview_response(state).await;
        }
        "automation.save_global" => {
            if !valid_automation_params(&request.operation, &params) {
                return Err(invalid());
            }
            let Some(Value::Array(items)) = params.remove("skills") else {
                return Err(invalid());
            };
            let selected = items
                .into_iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            let home = state.home.clone();
            tokio::task::spawn_blocking(move || {
                crate::automations::save_global_skills(&home, selected)
            })
            .await
            .map_err(|error| ApiFailure::conflict(safe_error_detail(&error.to_string())))?
            .map_err(|error| ApiFailure::conflict(safe_error_detail(&error.to_string())))?;
            return overview_response(state).await;
        }
        _ => {}
    }
    let Some(Value::String(workspace)) = params.remove("workspace") else {
        return Err(invalid());
    };
    let Some(Value::String(workspace_id)) = params.remove("workspace_id") else {
        return Err(invalid());
    };
    let id = Uuid::try_parse(&workspace_id).map_err(|_| invalid())?;
    if id.is_nil() || !valid_automation_params(&request.operation, &params) {
        return Err(invalid());
    }
    let Workspace {
        root,
        access,
        writable,
        ..
    } = resolve(state, workspace.into(), Some(id))
        .await
        .map_err(|error| ApiFailure::forbidden(safe_error_detail(&error.to_string())))?;
    if !writable
        && matches!(
            request.operation.as_str(),
            "automation.comment"
                | "automation.takeover"
                | "automation.release"
                | "automation.approve"
                | "automation.resume"
                | "automation.check_ci"
        )
    {
        return Err(ApiFailure::forbidden("This workspace is read-only"));
    }
    crate::automations::execute(
        &state.home,
        id,
        &root,
        access,
        &request.operation,
        request.request_id,
        Value::Object(params),
    )
    .await
    .map_err(|error| {
        if error.is::<crate::automations::InvalidSetup>() {
            ApiFailure::invalid(crate::automations::safe_invalid_detail(&error))
        } else {
            let detail = safe_error_detail(&error.to_string());
            ApiFailure::conflict(detail)
        }
    })
}

pub(super) async fn scheduled_delivery(state: &ServerState, root: PathBuf) -> Result<()> {
    let Workspace {
        id, root, access, ..
    } = resolve(state, root, None).await?;
    let Ok(gate) = state.work_gate.try_read() else {
        return Ok(());
    };
    if *gate {
        return Ok(());
    }
    crate::automations::drive(&state.home, id, &root, access)
}

pub(super) async fn scheduled_scan(
    state: &ServerState,
    root: PathBuf,
    revision: u64,
    last_tick: u64,
) -> Result<()> {
    let Workspace {
        id, root, access, ..
    } = resolve(state, root, None).await?;
    let Ok(gate) = state.work_gate.try_read() else {
        return Ok(());
    };
    if *gate {
        return Ok(());
    }
    // A missed heartbeat, restart or repeated snapshot represents the same
    // occurrence until admission advances last_tick in the ledger.
    let request_id = Uuid::new_v5(
        &id,
        format!("automation.scan:{revision}:{last_tick}").as_bytes(),
    );
    crate::automations::execute(
        &state.home,
        id,
        &root,
        access,
        "automation.scan",
        request_id,
        json!({"revision": revision, "restart": false, "scheduled": true}),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::workspace_store::RegisterWorkspace;
    use std::fs;

    #[test]
    fn interactive_contract_excludes_scheduled_and_forged_sources() {
        let run = json!({"revision": 4, "run_id":Uuid::new_v4(), "generation":3});
        let issue =
            json!({"revision": 4, "number":12, "fingerprint":"fingerprint", "base_sha":"sha"});
        let mut approval = issue.clone();
        approval["approval"] = json!({});
        let actions = [
            ("automation.overview", json!({})),
            ("automation.add_project", json!({"path": "/tmp/repo"})),
            (
                "automation.remove_project",
                json!({"workspace_id": Uuid::new_v4()}),
            ),
            (
                "automation.save_global",
                json!({"skills": ["magpie-style-dev-paradigm"]}),
            ),
            ("automation.list", json!({})),
            ("automation.diagnose", json!({})),
            ("automation.takeover", run.clone()),
            ("automation.release", run.clone()),
            ("automation.save", json!({"config":{"revision":0}})),
            ("automation.scan", json!({"revision":4,"restart":true})),
            ("automation.cancel_scan", json!({"scan_id":Uuid::new_v4()})),
            ("automation.reject", issue.clone()),
            (
                "automation.comment",
                json!({"revision": 4, "number":12, "fingerprint":"fingerprint", "base_sha":"sha", "body":"please clarify"}),
            ),
            ("automation.approve", approval),
            ("automation.cancel", run.clone()),
            ("automation.resume", run.clone()),
            ("automation.check_ci", run),
        ];
        for (operation, params) in actions {
            assert!(willdeep_runtime_protocol::SUPPORTED_OPERATIONS.contains(&operation));
            let params = params.as_object().unwrap();
            assert!(valid_automation_params(operation, params));
            for key in params.keys() {
                let mut missing = params.clone();
                missing.remove(key);
                assert!(!valid_automation_params(operation, &missing));
            }
            for key in [
                "scheduled",
                "session_id",
                "origin_client",
                "request_id",
                "workspace_id",
            ] {
                let mut forged = params.clone();
                forged.insert(key.into(), json!(true));
                assert!(!valid_automation_params(operation, &forged));
            }
        }
        assert!(!valid_automation_params("automation.merge", &Map::new()));
    }

    #[test]
    fn guidance_cannot_be_combined_with_restart_or_other_actions() {
        let mut params =
            json!({"revision":4,"run_id":Uuid::new_v4(),"generation":1,"guidance":"center"});
        for action in [
            "automation.resume",
            "automation.release",
            "automation.takeover",
            "automation.check_ci",
        ] {
            assert_eq!(
                valid_automation_params(action, params.as_object().unwrap()),
                action == "automation.resume"
            );
        }
        params["restart_builtin"] = json!(true);
        assert!(!valid_automation_params(
            "automation.resume",
            params.as_object().unwrap()
        ));
    }

    #[test]
    fn restart_is_only_valid_for_an_explicit_resume() {
        let mut params =
            json!({"revision":4,"run_id":Uuid::new_v4(),"generation":1,"restart_builtin":true});
        for action in [
            "automation.resume",
            "automation.cancel",
            "automation.check_ci",
        ] {
            assert_eq!(
                valid_automation_params(action, params.as_object().unwrap()),
                action == "automation.resume"
            );
        }
        params["restart_builtin"] = json!(false);
        assert!(!valid_automation_params(
            "automation.resume",
            params.as_object().unwrap()
        ));
    }

    #[test]
    fn targeted_scan_requires_distinct_github_numbers_and_no_restart() {
        let accepts = |ids: Value, restart: bool| {
            let params = json!({"revision":4,"restart":restart,"issue_numbers":ids});
            valid_automation_params("automation.scan", params.as_object().unwrap())
        };
        assert!(accepts(json!([127, 126]), false));
        assert!(!accepts(json!([130]), true));
        for ids in [
            json!([]),
            json!(null),
            json!([0]),
            json!([1, 1]),
            json!(["2"]),
            json!([1, 2, 3, 4]),
            json!([2147483648_u64]),
        ] {
            assert!(!accepts(ids, false));
        }
    }

    #[test]
    fn historical_registration_does_not_outlive_project_authorization() {
        use crate::daemon::{SaveProject, workspace_store::project_catalog::ProjectFolder};
        let home = std::env::temp_dir().join(format!("automation-project-{}", Uuid::new_v4()));
        let root = home.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let store = Arc::new(WorkspaceStore::open(home.join("workspaces.json")).unwrap());
        let candidate = store.prepare_project_folder(&root).unwrap();
        let project = Uuid::new_v4();
        let save = |revision, folders: Vec<ProjectFolder>| {
            store
                .save_project(
                    project,
                    SaveProject {
                        operation_id: Uuid::new_v4(),
                        name: "Automation".into(),
                        revision,
                        confirm_delete: folders.is_empty(),
                        folders,
                    },
                )
                .unwrap()
        };
        let saved = save(
            0,
            vec![ProjectFolder::Candidate {
                candidate_id: candidate.candidate_id,
            }],
        )
        .unwrap();
        let (id, access) = workspace_access(store.clone(), &candidate.path, None).unwrap();
        assert!(access().is_ok());
        assert!(save(saved.revision, vec![]).is_none());
        assert!(store.get(id).unwrap().is_some());
        assert!(access().is_err());
        assert!(workspace_access(store.clone(), &candidate.path, Some(id)).is_err());
        assert!(workspace_access(store.clone(), &candidate.path, None).is_err());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn live_access_rechecks_registration_directory_and_read_only_changes() {
        let home = std::env::temp_dir().join(format!("automation-access-{}", Uuid::new_v4()));
        let root = home.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let store = Arc::new(WorkspaceStore::open(home.join("workspaces.json")).unwrap());
        let register = |access| {
            store
                .register(RegisterWorkspace {
                    root: root.clone(),
                    name: None,
                    access,
                    provider_profile: None,
                    skills: vec![],
                    mcp_servers: vec![],
                })
                .unwrap()
                .0
                .id
        };
        let id = register(WorkspaceAccess::Smart);
        assert!(workspace_access(store.clone(), &root, Some(Uuid::new_v4())).is_err());
        assert!(workspace_access(store.clone(), &home, None).is_err());
        let (_, access) = workspace_access(store.clone(), &root, Some(id)).unwrap();
        assert!(access().unwrap());
        assert_eq!(register(WorkspaceAccess::ReadOnly), id);
        assert!(!access().unwrap());
        store.remove(id).unwrap();
        let replacement = register(WorkspaceAccess::FullAccess);
        assert_ne!(replacement, id);
        assert!(access().is_err());
        assert!(workspace_access(store.clone(), &root, Some(id)).is_err());
        let (current, scheduled) = workspace_access(store.clone(), &root, None).unwrap();
        assert_eq!(current, replacement);
        fs::rename(&root, home.join("retained")).unwrap();
        #[cfg(unix)]
        fs::create_dir(&root).unwrap();
        assert!(scheduled().is_err());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn add_project_registers_new_and_existing_git_directories() {
        let home = std::env::temp_dir().join(format!("automation-add-git-{}", Uuid::new_v4()));
        let existing_repo = home.join("existing");
        let brand_new_repo = home.join("brand-new");
        let non_git_dir = home.join("plain");
        fs::create_dir_all(existing_repo.join(".git")).unwrap();
        fs::create_dir_all(brand_new_repo.join(".git")).unwrap();
        fs::create_dir_all(&non_git_dir).unwrap();
        let existing_root = existing_repo.canonicalize().unwrap();
        let new_root = brand_new_repo.canonicalize().unwrap();
        let non_git_root = non_git_dir.canonicalize().unwrap();

        assert!(resolve_git_repo_root(&non_git_root).is_err());
        assert_eq!(
            resolve_git_repo_root(&existing_root).unwrap(),
            existing_root
        );
        assert_eq!(resolve_git_repo_root(&new_root).unwrap(), new_root);

        let store = Arc::new(WorkspaceStore::open(home.join("workspaces.json")).unwrap());
        let (legacy, _) = store
            .register(RegisterWorkspace {
                root: existing_root.clone(),
                name: None,
                access: WorkspaceAccess::Smart,
                provider_profile: None,
                skills: vec![],
                mcp_servers: vec![],
            })
            .unwrap();
        assert_eq!(
            ensure_project_registered(&store, &existing_root).unwrap(),
            legacy.id
        );

        let added_id = ensure_project_registered(&store, &new_root).unwrap();
        assert_ne!(added_id, legacy.id);
        let (_, access) = workspace_access(store.clone(), &new_root, Some(added_id)).unwrap();
        assert!(access().unwrap());

        fs::remove_dir_all(home).unwrap();
    }
}
