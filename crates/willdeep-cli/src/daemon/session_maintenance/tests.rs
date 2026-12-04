use super::*;
use crate::daemon::{
    RuntimeTaskStatus,
    session_store::CreateRuntimeTurn,
    tests::{test_runtime_session_store, test_server_state_with_scheduler},
};

struct Fixture {
    root: PathBuf,
    state: ServerState,
    _scheduler: tokio::sync::mpsc::UnboundedReceiver<Uuid>,
    session: Uuid,
    source: Uuid,
    task: Uuid,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("willdeep-maintenance-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let sessions = test_runtime_session_store(&root);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let state = test_server_state_with_scheduler(&root, sessions.clone(), tx);
        state.workspaces.ensure_registered(&root).unwrap();
        let session = sessions
            .create(session_store::CreateRuntimeSession {
                id: None,
                workspace: root.clone(),
                profile: None,
                model: None,
                config: None,
                title: None,
            })
            .unwrap()
            .id;
        let source = sessions
            .enqueue_turn(session, input("inspect", "tui"))
            .unwrap()
            .0
            .id;
        assert_eq!(
            sessions.claim_next(session).unwrap().unwrap().metadata.id,
            source
        );
        let task = Uuid::new_v4();
        assert!(sessions.bind_task(source, task).unwrap());
        Self {
            root,
            state,
            _scheduler: rx,
            session,
            source,
            task,
        }
    }

    fn propose(&self, action: MaintenanceAction) -> MaintenanceProposal {
        let request = ApiRequest::new(
            PROPOSE,
            serde_json::json!({"session_id": self.session, "source_turn_id": self.source, "action": action}),
        );
        let value = dispatch(&self.state, &request).unwrap();
        serde_json::from_value(value["proposal"].clone()).unwrap()
    }

    fn finish_source(&self) {
        let core = willdeep_core::SessionStore::new(&self.root)
            .load(self.session)
            .unwrap();
        self.state
            .sessions
            .record_execution_end(self.task, core.messages.len(), core.compression_generation)
            .unwrap();
        self.state
            .sessions
            .complete_task(self.task, RuntimeTaskStatus::Completed, None)
            .unwrap();
    }

    fn act(
        &self,
        operation: &str,
        session_id: Uuid,
        proposal_id: Uuid,
    ) -> Result<MaintenanceProposal, ApiFailure> {
        let request = ApiRequest::new(
            operation,
            serde_json::json!(ActOnMaintenanceParams {
                session_id,
                proposal_id
            }),
        );
        dispatch(&self.state, &request).map(|value| serde_json::from_value(value).unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

fn input(prompt: &str, origin: &str) -> CreateRuntimeTurn {
    CreateRuntimeTurn {
        team_control: None,
        request_id: Uuid::new_v4(),
        prompt: prompt.into(),
        attachments: Vec::new(),
        origin_client: Some(origin.into()),
        defer_until_released: false,
    }
}

#[test]
fn a_compression_proposal_is_durable_and_only_confirmation_queues_it_once() {
    let fixture = Fixture::new();
    let proposal = fixture.propose(MaintenanceAction::Compress);
    assert_eq!(proposal.status, MaintenanceState::Pending);
    let persisted = child_sessions::ChildStore::new(&fixture.root)
        .transaction(|ledger| Ok(ledger.maintenance[&proposal.id]))
        .unwrap();
    assert_eq!(persisted, proposal);
    assert!(fixture.act(CONFIRM, fixture.session, proposal.id).is_err());
    assert_eq!(
        fixture
            .state
            .sessions
            .list_turns(fixture.session)
            .unwrap()
            .len(),
        1
    );
    fixture.finish_source();
    assert!(fixture.act(CONFIRM, Uuid::new_v4(), proposal.id).is_err());
    let accepted = fixture.act(CONFIRM, fixture.session, proposal.id).unwrap();
    let MaintenanceState::CompressionQueued { turn_id } = accepted.status else {
        panic!("Expected a queued compression receipt")
    };
    assert_eq!(
        fixture.act(CONFIRM, fixture.session, proposal.id).unwrap(),
        accepted
    );
    assert_eq!(
        fixture
            .state
            .sessions
            .list_turns(fixture.session)
            .unwrap()
            .len(),
        2
    );
    assert!(
        fixture
            .state
            .sessions
            .queued_messages(fixture.session)
            .unwrap()
            .is_empty(),
        "approved maintenance cannot be edited as a queued user prompt"
    );
    let claimed = fixture
        .state
        .sessions
        .claim_next(fixture.session)
        .unwrap()
        .unwrap();
    assert_eq!(claimed.metadata.id, turn_id);
    assert_eq!(claimed.request.prompt, "/compress");
}

#[test]
fn archive_preserves_history_and_a_repeated_confirmation_cannot_rearchive() {
    let fixture = Fixture::new();
    let proposal = fixture.propose(MaintenanceAction::Archive);
    let core = willdeep_core::SessionStore::new(&fixture.root);
    core.update(fixture.session, |session| {
        session
            .messages
            .push(willdeep_core::Message::user("keep this history"))
    })
    .unwrap();
    fixture.finish_source();
    assert_eq!(
        fixture
            .act(CONFIRM, fixture.session, proposal.id)
            .unwrap()
            .status,
        MaintenanceState::Archived
    );
    assert_eq!(
        core.load(fixture.session).unwrap().messages[0].content,
        "keep this history"
    );
    assert_eq!(
        fixture
            .state
            .sessions
            .get(fixture.session)
            .unwrap()
            .unwrap()
            .status,
        RuntimeSessionStatus::Archived
    );
    fixture.state.sessions.unarchive(fixture.session).unwrap();
    assert_eq!(
        fixture
            .act(CONFIRM, fixture.session, proposal.id)
            .unwrap()
            .status,
        MaintenanceState::Archived
    );
    assert_eq!(
        fixture
            .state
            .sessions
            .get(fixture.session)
            .unwrap()
            .unwrap()
            .status,
        RuntimeSessionStatus::Idle
    );
    let archived_events = fixture
        .state
        .events
        .read_after(0, 50)
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "session.archived")
        .collect::<Vec<_>>();
    assert_eq!(archived_events.len(), 1);
    assert_eq!(
        archived_events[0].message,
        format!("session_id={}", fixture.session)
    );
}

#[test]
fn queued_or_newer_work_and_dismissal_prevent_the_effect() {
    let fixture = Fixture::new();
    let proposal = fixture.propose(MaintenanceAction::Archive);
    fixture.finish_source();
    let newer = fixture
        .state
        .sessions
        .enqueue_turn(fixture.session, input("newer", "tui"))
        .unwrap()
        .0;
    assert!(fixture.act(CONFIRM, fixture.session, proposal.id).is_err());
    fixture.state.sessions.request_cancel(newer.id).unwrap();
    assert!(fixture.act(CONFIRM, fixture.session, proposal.id).is_err());
    assert_eq!(
        fixture
            .act(DISMISS, fixture.session, proposal.id)
            .unwrap()
            .status,
        MaintenanceState::Dismissed
    );
    assert!(fixture.act(CONFIRM, fixture.session, proposal.id).is_err());
    assert_ne!(
        fixture
            .state
            .sessions
            .get(fixture.session)
            .unwrap()
            .unwrap()
            .status,
        RuntimeSessionStatus::Archived
    );
}
