//! The daemon resolves a registered folder again at admission and at every
//! authorization check. No request supplies the effective access policy.
use super::{
    ServerState, WorkspaceAccess,
    control_api::{ApiFailure, ApiResult},
    workspace_store::WorkspaceStore,
};
use anyhow::{Context, Result, ensure};
use axum::http::StatusCode;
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
        "automation.list" => fields.is_empty(),
        "automation.save" => {
            fields.len() == 1
                && fields
                    .get("config")
                    .is_some_and(|config| config["revision"].is_u64())
        }
        "automation.scan" => {
            fields.len() == 2
                && number("revision")
                && fields.get("restart").is_some_and(Value::is_boolean)
        }
        "automation.cancel_scan" => fields.len() == 1 && id("scan_id"),
        "automation.reject" | "automation.approve" => {
            let approval = operation == "automation.approve";
            fields.len() == 4 + usize::from(approval)
                && number("revision")
                && number("number")
                && text("fingerprint")
                && text("base_sha")
                && (!approval || fields.get("approval").is_some_and(Value::is_object))
        }
        "automation.cancel" | "automation.resume" | "automation.check_ci" => {
            fields.len() == 3 && number("revision") && id("run_id") && number("generation")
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

pub(super) async fn dispatch(state: &ServerState, request: &ApiRequest) -> ApiResult {
    let invalid = || ApiFailure::invalid("Invalid automation request");
    let Value::Object(mut params) = request.params.clone() else {
        return Err(invalid());
    };
    let Some(Value::String(workspace)) = params.remove("workspace") else {
        return Err(invalid());
    };
    let Some(Value::String(workspace_id)) = params.remove("workspace_id") else {
        return Err(invalid());
    };
    let id = Uuid::try_parse(&workspace_id).map_err(|_| invalid())?;
    if request.request_id.is_nil()
        || id.is_nil()
        || !valid_automation_params(&request.operation, &params)
    {
        return Err(invalid());
    }
    let Workspace {
        root,
        access,
        writable,
        ..
    } = resolve(state, workspace.into(), Some(id))
        .await
        .map_err(|_| ApiFailure::from_status(StatusCode::FORBIDDEN))?;
    if !writable
        && matches!(
            request.operation.as_str(),
            "automation.approve" | "automation.resume" | "automation.check_ci"
        )
    {
        return Err(ApiFailure::from_status(StatusCode::FORBIDDEN));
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
        let detail = safe_error_detail(&error.to_string());
        if error.is::<crate::automations::InvalidSetup>() {
            ApiFailure::invalid(detail)
        } else {
            ApiFailure::conflict(detail)
        }
    })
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
            ("automation.list", json!({})),
            ("automation.save", json!({"config":{"revision":0}})),
            ("automation.scan", json!({"revision":4,"restart":true})),
            ("automation.cancel_scan", json!({"scan_id":Uuid::new_v4()})),
            ("automation.reject", issue),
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
}
