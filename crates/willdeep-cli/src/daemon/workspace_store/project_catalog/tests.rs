use super::*;

struct Fixture {
    home: PathBuf,
    workspace_file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home =
            std::env::temp_dir().join(format!("willdeep-project-catalog-{}", Uuid::new_v4()));
        fs::create_dir(&home).unwrap();
        let home = home.canonicalize().unwrap();
        let workspace_file = home.join("runtime").join("workspaces.json");
        Self {
            home,
            workspace_file,
        }
    }

    fn catalog(&self) -> ProjectCatalog {
        ProjectCatalog::open(&self.workspace_file).unwrap()
    }

    fn directory(&self, name: &str) -> PathBuf {
        let path = self.home.join(name);
        fs::create_dir(&path).unwrap();
        path.canonicalize().unwrap()
    }

    fn legacy(&self, name: &str) -> RuntimeWorkspace {
        RuntimeWorkspace {
            schema: WORKSPACE_SCHEMA,
            id: Uuid::new_v4(),
            name: name.to_owned(),
            root: self.directory(name),
            access: WorkspaceAccess::ReadOnly,
            approval_mode_configured: true,
            provider_profile: None,
            skills: Vec::new(),
            mcp_servers: Vec::new(),
            created_at: 1,
            updated_at: 1,
            active: true,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.home) {
            eprintln!("clean project catalog test fixture: {error}");
        }
    }
}

fn request(revision: u64, folders: Vec<ProjectFolder>) -> SaveProject {
    SaveProject {
        name: "Product".into(),
        revision,
        operation_id: Uuid::new_v4(),
        folders,
        confirm_delete: false,
    }
}

fn candidate(value: &FolderCandidate) -> ProjectFolder {
    ProjectFolder::Candidate {
        candidate_id: value.candidate_id,
    }
}

fn workspace(workspace_id: Uuid) -> ProjectFolder {
    ProjectFolder::Workspace { workspace_id }
}

#[test]
fn projects_project_legacy_and_keep_the_registry_file_unchanged() {
    let fixture = Fixture::new();
    let legacy = vec![fixture.legacy("Legacy")];
    let old = &legacy[0];
    fs::create_dir(fixture.workspace_file.parent().unwrap()).unwrap();
    let registry =
        serde_json::to_vec(&serde_json::json!({"schema": 1, "active_id": old.id, "items": legacy}))
            .unwrap();
    fs::write(&fixture.workspace_file, &registry).unwrap();
    let mut catalog = fixture.catalog();
    assert_eq!(
        catalog.list(&legacy),
        vec![RuntimeProject {
            id: old.id,
            name: old.name.clone(),
            revision: 0,
            folders: legacy.clone()
        }]
    );
    assert_eq!(
        catalog.validate_member(old.id, old.id, &legacy).unwrap(),
        *old
    );

    let target = Uuid::new_v4();
    assert!(matches!(
        catalog.save(target, request(0, vec![workspace(old.id)]), &legacy),
        Err(ProjectError::MemberNotFound)
    ));
    let pending = catalog.prepare(&old.root, &legacy).unwrap();
    assert_eq!(pending.implicit_project_name.as_deref(), Some("Legacy"));
    assert!(!catalog.path.exists());

    let other = catalog.prepare(&fixture.directory("New"), &legacy).unwrap();
    let saved = catalog
        .save(
            target,
            request(0, vec![candidate(&other), candidate(&pending)]),
            &legacy,
        )
        .unwrap()
        .unwrap();
    assert_eq!(saved.revision, 1);
    assert_eq!(saved.folders[0].access, WorkspaceAccess::Smart);
    assert!(!saved.folders[0].approval_mode_configured);
    assert_eq!(saved.folders[1], *old);
    assert_eq!(fs::read(&fixture.workspace_file).unwrap(), registry);
    assert!(matches!(
        catalog.validate_member(old.id, old.id, &legacy),
        Err(ProjectError::MemberNotFound)
    ));
    assert_eq!(
        catalog.validate_member(target, old.id, &legacy).unwrap(),
        *old
    );
    assert!(matches!(
        catalog.save(target, request(0, vec![workspace(old.id)]), &legacy),
        Err(ProjectError::RevisionConflict)
    ));
    assert_eq!(fixture.catalog().list(&legacy), vec![saved]);
}

#[test]
fn revision_zero_promotes_its_own_legacy_singleton_without_extra_candidate() {
    let fixture = Fixture::new();
    let legacy = vec![fixture.legacy("Keep")];
    let id = legacy[0].id;
    let mut catalog = fixture.catalog();
    let saved = catalog
        .save(id, request(0, vec![workspace(id)]), &legacy)
        .unwrap()
        .unwrap();
    assert_eq!(saved.id, id);
    assert_eq!(saved.revision, 1);
    assert_eq!(saved.folders, legacy);
    assert_eq!(catalog.validate_member(id, id, &legacy).unwrap(), legacy[0]);
}

#[test]
fn disallows_duplicate_directories_and_reports_current_explicit_owner() {
    let fixture = Fixture::new();
    let path = fixture.directory("Shared");
    let mut catalog = fixture.catalog();
    let first = catalog.prepare(&path, &[]).unwrap();
    let second = catalog.prepare(&path, &[]).unwrap();
    let owner = Uuid::new_v4();
    assert!(matches!(
        catalog.save(
            owner,
            request(0, vec![candidate(&first), candidate(&second)]),
            &[]
        ),
        Err(ProjectError::DuplicateFolder)
    ));
    assert!(catalog.managed_workspaces().next().is_none());
    assert!(!catalog.path.exists());

    catalog
        .save(owner, request(0, vec![candidate(&first)]), &[])
        .unwrap();
    let pending = catalog.prepare(&path, &[]).unwrap();
    assert!(
        matches!(catalog.save(Uuid::new_v4(), request(0, vec![candidate(&pending)]), &[]), Err(ProjectError::FolderOwned { project_id }) if project_id == owner)
    );
    assert_eq!(catalog.managed_workspaces().count(), 1);
}

#[test]
fn deletion_keeps_metadata_and_hides_re_registered_legacy_roots() {
    let fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    let mut legacy = vec![fixture.legacy("Imported")];
    let path = fixture.directory("Managed");
    let legacy_candidate = catalog.prepare(&legacy[0].root, &legacy).unwrap();
    let managed_candidate = catalog.prepare(&path, &legacy).unwrap();
    let id = Uuid::new_v4();
    let saved = catalog
        .save(
            id,
            request(
                0,
                vec![candidate(&legacy_candidate), candidate(&managed_candidate)],
            ),
            &legacy,
        )
        .unwrap()
        .unwrap();
    let mut managed = saved.folders[1].clone();
    managed.approval_mode_configured = true;
    managed.access = WorkspaceAccess::Strict;
    catalog.update_managed(managed.clone()).unwrap();
    catalog.set_active(managed.id).unwrap();
    let prior_confirmation = catalog.prepare(&path, &legacy).unwrap();
    let mut deletion = request(1, vec![]);
    assert!(matches!(
        catalog.save(id, deletion.clone(), &legacy),
        Err(ProjectError::DeleteConfirmationRequired)
    ));
    deletion.confirm_delete = true;
    assert_eq!(catalog.save(id, deletion.clone(), &legacy).unwrap(), None);

    let replacement_id = Uuid::new_v4();
    assert!(matches!(
        catalog.save(
            replacement_id,
            request(0, vec![candidate(&prior_confirmation)]),
            &legacy
        ),
        Err(ProjectError::CandidateExpired)
    ));
    legacy[0].id = Uuid::new_v4();
    let mut catalog = fixture.catalog();
    assert_eq!(catalog.save(id, deletion, &legacy).unwrap(), None);
    assert!(catalog.list(&legacy).is_empty());
    assert!(catalog.is_hidden(&path));
    assert!(catalog.is_hidden(&legacy[0].root));
    assert_eq!(catalog.active_id(), Some(managed.id));
    assert!(catalog.managed_workspaces().next().unwrap().active);
    assert!(catalog.validate_root(&path).is_ok());
    assert!(matches!(
        catalog.save(
            replacement_id,
            request(0, vec![workspace(managed.id)]),
            &legacy
        ),
        Err(ProjectError::MemberNotFound)
    ));
    let fresh = catalog.prepare(&path, &legacy).unwrap();
    let admitted = catalog
        .save(replacement_id, request(0, vec![candidate(&fresh)]), &legacy)
        .unwrap()
        .unwrap();
    assert_eq!(admitted.folders[0].id, managed.id);
    assert_eq!(admitted.folders[0].access, managed.access);
    assert!(admitted.folders[0].approval_mode_configured);
}

#[test]
fn receipts_replay_the_original_result_after_a_later_edit_and_restart() {
    let fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    let path = fixture.directory("Member");
    let token = catalog.prepare(&path, &[]).unwrap();
    let id = Uuid::new_v4();
    let creation = request(0, vec![candidate(&token)]);
    let saved = catalog.save(id, creation.clone(), &[]).unwrap().unwrap();
    let mut edit = request(1, vec![workspace(saved.folders[0].id)]);
    edit.name = "Renamed".to_owned();
    let edited = catalog.save(id, edit, &[]).unwrap().unwrap();
    assert_eq!(edited.revision, 2);
    let mut catalog = fixture.catalog();
    assert_eq!(
        catalog.save(id, creation.clone(), &[]).unwrap(),
        Some(saved)
    );
    assert_eq!(catalog.list(&[]), vec![edited]);
    assert!(matches!(
        catalog.save(Uuid::new_v4(), creation, &[]),
        Err(ProjectError::OperationConflict)
    ));
}

#[test]
fn replacing_roots_revokes_the_current_grant_until_reconfirmed() {
    let fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    let legacy = vec![fixture.legacy("Legacy")];
    let managed = fixture.directory("Managed");
    let tokens = [
        catalog.prepare(&legacy[0].root, &legacy).unwrap(),
        catalog.prepare(&managed, &legacy).unwrap(),
    ];
    let id = Uuid::new_v4();
    let admitted = catalog
        .save(
            id,
            request(0, tokens.iter().map(candidate).collect()),
            &legacy,
        )
        .unwrap()
        .unwrap();
    let managed_id = admitted.folders[1].id;

    fs::rename(&legacy[0].root, fixture.home.join("legacy-old")).unwrap();
    fs::create_dir(&legacy[0].root).unwrap();
    fs::rename(&managed, fixture.home.join("managed-old")).unwrap();
    fs::create_dir(&managed).unwrap();
    assert!(catalog.validate_root(&managed).is_err());
    assert!(catalog.validate_root(&legacy[0].root).is_ok());
    for folder in &admitted.folders {
        assert!(matches!(
            catalog.validate_member(id, folder.id, &legacy),
            Err(ProjectError::DirectoryChanged)
        ));
    }
    let tokens = [
        catalog.prepare(&legacy[0].root, &legacy).unwrap(),
        catalog.prepare(&managed, &legacy).unwrap(),
    ];
    catalog
        .save(
            id,
            request(1, tokens.iter().map(candidate).collect()),
            &legacy,
        )
        .unwrap();
    let catalog = fixture.catalog();
    assert!(catalog.validate_root(&managed).is_ok());
    assert_eq!(
        catalog
            .validate_member(id, managed_id, &legacy)
            .unwrap()
            .root,
        managed
    );
    assert_eq!(
        catalog.validate_member(id, legacy[0].id, &legacy).unwrap(),
        legacy[0]
    );
}

#[cfg(unix)]
#[test]
fn changed_symlink_source_is_rejected_at_commit_and_at_runtime() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let one = fixture.directory("One");
    let two = fixture.directory("Two");
    let alias = fixture.home.join("Selected");
    symlink(&one, &alias).unwrap();
    let mut catalog = fixture.catalog();
    let first = catalog.prepare(&alias, &[]).unwrap();
    fs::remove_file(&alias).unwrap();
    symlink(&two, &alias).unwrap();
    let id = Uuid::new_v4();
    assert!(matches!(
        catalog.save(id, request(0, vec![candidate(&first)]), &[]),
        Err(ProjectError::DirectoryChanged)
    ));
    assert!(catalog.list(&[]).is_empty());

    fs::remove_file(&alias).unwrap();
    symlink(&one, &alias).unwrap();
    let pending = catalog.prepare(&alias, &[]).unwrap();
    catalog
        .save(id, request(0, vec![candidate(&pending)]), &[])
        .unwrap();
    assert!(catalog.validate_root(&alias).is_ok());
    fs::remove_file(&alias).unwrap();
    symlink(&two, &alias).unwrap();
    assert!(catalog.validate_root(&alias).is_err());
    assert!(catalog.validate_root(&two).is_ok());
    fs::rename(&one, fixture.home.join("One-old")).unwrap();
    symlink(&two, &one).unwrap();
    assert!(fixture.catalog().validate_root(&one).is_err());
}

#[test]
fn candidates_are_bounded_short_lived_and_cannot_survive_restart() {
    let fixture = Fixture::new();
    let path = fixture.directory("Directory");
    let mut catalog = fixture.catalog();
    let evicted = catalog.prepare(&path, &[]).unwrap();
    for _ in 0..MAX_CANDIDATES {
        catalog.prepare(&path, &[]).unwrap();
    }
    assert_eq!(catalog.candidates.len(), MAX_CANDIDATES);
    let id = Uuid::new_v4();
    assert!(matches!(
        catalog.save(id, request(0, vec![candidate(&evicted)]), &[]),
        Err(ProjectError::CandidateExpired)
    ));
    let expires = catalog.prepare(&path, &[]).unwrap();
    catalog.candidates.back_mut().unwrap().issued_at = Instant::now() - CANDIDATE_TTL;
    assert!(matches!(
        catalog.save(id, request(0, vec![candidate(&expires)]), &[]),
        Err(ProjectError::CandidateExpired)
    ));
    let valid = catalog.prepare(&path, &[]).unwrap();
    assert!(matches!(
        fixture
            .catalog()
            .save(id, request(0, vec![candidate(&valid)]), &[]),
        Err(ProjectError::CandidateExpired)
    ));
}

#[test]
fn enabled_catalog_fails_closed_if_corrupt_or_missing() {
    let fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    let path = fixture.directory("Protected");
    let token = catalog.prepare(&path, &[]).unwrap();
    catalog
        .save(Uuid::new_v4(), request(0, vec![candidate(&token)]), &[])
        .unwrap();
    assert!(catalog.path.with_file_name(ENABLED_FILE).is_file());

    fs::write(&catalog.path, b"{}").unwrap();
    assert!(ProjectCatalog::open(&fixture.workspace_file).is_err());
    fs::remove_file(&catalog.path).unwrap();
    assert!(ProjectCatalog::open(&fixture.workspace_file).is_err());
    assert!(catalog.set_active(Uuid::new_v4()).is_err());
}

#[test]
fn failed_commit_leaves_no_grants_or_receipts_and_can_retry() {
    let fixture = Fixture::new();
    let mut catalog = fixture.catalog();
    let parent = catalog.path.parent().unwrap().to_path_buf();
    fs::create_dir(&parent).unwrap();
    let marker = catalog.path.with_file_name(ENABLED_FILE);
    fs::create_dir(&marker).unwrap();
    let selected = fixture.directory("No half commit");
    let token = catalog.prepare(&selected, &[]).unwrap();
    let id = Uuid::new_v4();
    let save = request(0, vec![candidate(&token)]);
    assert!(matches!(
        catalog.save(id, save.clone(), &[]),
        Err(ProjectError::Other(_))
    ));
    assert!(catalog.list(&[]).is_empty());
    assert!(catalog.managed_workspaces().next().is_none());
    assert!(catalog.state.receipts.is_empty());
    assert!(!fs::read_dir(&parent).unwrap().any(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_some_and(|ext| ext == "tmp")
    }));
    fs::remove_dir(marker).unwrap();
    assert!(catalog.save(id, save, &[]).unwrap().is_some());
}

#[test]
fn folder_request_accepts_exactly_one_id_and_path_errors_are_safe() {
    let id = Uuid::new_v4();
    let both = serde_json::json!({"workspace_id": id, "candidate_id": id});
    assert!(serde_json::from_value::<ProjectFolder>(both).is_err());
    let reference = workspace(id);
    assert_eq!(
        serde_json::from_value::<ProjectFolder>(serde_json::to_value(&reference).unwrap()).unwrap(),
        reference
    );
    let fixture = Fixture::new();
    let error = fixture
        .catalog()
        .prepare(&fixture.home.join("private-input"), &[])
        .unwrap_err();
    assert!(matches!(error, ProjectError::InvalidDirectory(_)));
    assert!(!error.to_string().contains("private-input"));
}
