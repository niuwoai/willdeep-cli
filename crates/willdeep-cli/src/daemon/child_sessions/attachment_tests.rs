//! Forwarding parent images into complete child conversations and peer notes.
use super::*;
use willdeep_runtime_protocol::ApiRequest;
use willdeep_runtime_protocol::child_session::ChildSessionTask;

fn image(name: &str) -> willdeep_core::MessageAttachment {
    willdeep_core::MessageAttachment::Image {
        name: name.into(),
        media_type: "image/png".into(),
        data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==".into(),
        width: 1,
        height: 1,
    }
}

fn text(name: &str, content: &str) -> willdeep_core::MessageAttachment {
    willdeep_core::MessageAttachment::Text {
        name: name.into(),
        content: content.into(),
    }
}

fn reference(attachments: &[willdeep_core::MessageAttachment]) -> String {
    willdeep_core::conversation::attachment_reference(attachments).unwrap()
}

fn enqueue_parent_turn(
    fixture: &Fixture,
    attachments: Vec<willdeep_core::MessageAttachment>,
    origin: Option<&str>,
) -> Uuid {
    let (turn, _) = fixture
        .state
        .sessions
        .enqueue_turn(
            fixture.parent,
            session_store::CreateRuntimeTurn {
                request_id: Uuid::new_v4(),
                team_control: None,
                prompt: "Work with the attached image".into(),
                attachments,
                origin_client: origin.map(str::to_owned),
                defer_until_released: false,
            },
        )
        .unwrap();
    let claimed = fixture
        .state
        .sessions
        .claim_next(fixture.parent)
        .unwrap()
        .unwrap();
    assert_eq!(claimed.metadata.id, turn.id);
    turn.id
}

fn start(fixture: &Fixture, request: &ApiRequest) -> ChildSessionTask {
    serde_json::from_value(
        dispatch_for_test(&fixture.state, request)
            .map_err(|error| format!("{error:?}"))
            .unwrap(),
    )
    .unwrap()
}

fn child_turn_attachments(
    fixture: &Fixture,
    task: &ChildSessionTask,
) -> Vec<willdeep_core::MessageAttachment> {
    fixture
        .state
        .sessions
        .turn_attachments(task.child_turn_id.expect("child Turn prepared"))
        .unwrap()
        .unwrap()
}

#[test]
fn fresh_child_forwards_the_calling_parent_turn_images() {
    let fixture = Fixture::new();
    let turn = enqueue_parent_turn(&fixture, vec![image("screen.png")], None);
    let mut request = fixture.request();
    request.params["created_from_turn_id"] = serde_json::json!(turn);
    request.params["forward_current_turn_images"] = serde_json::json!(true);
    request.params["subscription"] = serde_json::json!("none");
    let task = start(&fixture, &request);
    assert_eq!(
        child_turn_attachments(&fixture, &task),
        vec![image("screen.png")]
    );
}

#[test]
fn cross_turn_reference_selects_only_parent_session_images() {
    let fixture = Fixture::new();
    let turn = enqueue_parent_turn(&fixture, vec![image("earlier.png")], None);
    let reference = reference(&[image("earlier.png")]);
    // A successful Turn drops its private attachment copy; Core history is the
    // durable source for references that cross a completed boundary.
    let store = willdeep_core::SessionStore::new(&fixture.root);
    let mut core = store.load_baselined(fixture.parent).unwrap();
    core.messages
        .push(willdeep_core::Message::user_with_attachments(
            "Work with the attached image",
            vec![image("earlier.png")],
        ));
    store.save(&mut core).unwrap();
    let task_id = Uuid::new_v4();
    assert!(fixture.state.sessions.bind_task(turn, task_id).unwrap());
    fixture
        .state
        .sessions
        .complete_task(task_id, RuntimeTaskStatus::Completed, None)
        .unwrap();

    let mut request = fixture.request();
    request.params["attachment_refs"] = serde_json::json!([reference]);
    request.params["subscription"] = serde_json::json!("none");
    let task = start(&fixture, &request);
    assert_eq!(
        child_turn_attachments(&fixture, &task),
        vec![image("earlier.png")]
    );
}

#[test]
fn proposal_confirmation_survives_parent_turn_completion() {
    let fixture = Fixture::new();
    let turn = enqueue_parent_turn(
        &fixture,
        vec![image("deferred.png")],
        Some("web:retention-test"),
    );
    let mut request = fixture.request();
    request.params["created_from_turn_id"] = serde_json::json!(turn);
    request.params["forward_current_turn_images"] = serde_json::json!(true);
    let proposal = dispatch_for_test(&fixture.state, &request).unwrap();
    assert_eq!(proposal["attachments"]["count"], 1);
    assert!(turn_retention_required(&fixture.root, turn));

    // Completing the Turn without a Core image is the worst case: image
    // fallback rewrote history and the private copy is all that remains.
    let task_id = Uuid::new_v4();
    assert!(fixture.state.sessions.bind_task(turn, task_id).unwrap());
    fixture
        .state
        .sessions
        .complete_task(task_id, RuntimeTaskStatus::Completed, None)
        .unwrap();
    assert_eq!(
        fixture
            .state
            .sessions
            .turn_attachments(turn)
            .unwrap()
            .unwrap(),
        vec![image("deferred.png")]
    );

    let task: ChildSessionTask = serde_json::from_value(
        dispatch_for_test(
            &fixture.state,
            &ApiRequest::new(
                "session.child.proposal.start",
                serde_json::json!({
                    "parent_session_id": fixture.parent,
                    "proposal_id": request.request_id,
                }),
            ),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        child_turn_attachments(&fixture, &task),
        vec![image("deferred.png")]
    );
    // The source stays retained for dependency waits and retry.
    assert!(turn_retention_required(&fixture.root, turn));
}

#[test]
fn foreign_or_text_only_references_are_refused() {
    let fixture = Fixture::new();
    let foreign_workspace = fixture.root.join("foreign");
    std::fs::create_dir_all(&foreign_workspace).unwrap();
    let foreign = fixture
        .state
        .sessions
        .create(session_store::CreateRuntimeSession {
            id: None,
            workspace: foreign_workspace,
            profile: Some("fixture".into()),
            model: Some("fixture-model".into()),
            config: None,
            title: Some("Foreign".into()),
        })
        .unwrap()
        .id;
    let (foreign_turn, _) = fixture
        .state
        .sessions
        .enqueue_turn(
            foreign,
            session_store::CreateRuntimeTurn {
                request_id: Uuid::new_v4(),
                team_control: None,
                prompt: "Foreign image".into(),
                attachments: vec![image("private.png")],
                origin_client: None,
                defer_until_released: false,
            },
        )
        .unwrap();
    assert!(!foreign_turn.id.is_nil());
    fixture.state.sessions.claim_next(foreign).unwrap().unwrap();

    let mut foreign_request = fixture.request();
    foreign_request.params["attachment_refs"] =
        serde_json::json!([reference(&[image("private.png")])]);
    let error = format!(
        "{:?}",
        dispatch_for_test(&fixture.state, &foreign_request).unwrap_err()
    );
    assert!(
        error.contains("not available in the parent Session"),
        "{error}"
    );

    let text_turn = enqueue_parent_turn(&fixture, vec![text("notes.txt", "hello")], None);
    assert!(!text_turn.is_nil());
    let mut text_request = fixture.request();
    text_request.params["attachment_refs"] =
        serde_json::json!([reference(&[text("notes.txt", "hello")])]);
    let error = format!(
        "{:?}",
        dispatch_for_test(&fixture.state, &text_request).unwrap_err()
    );
    assert!(error.contains("contains no image"), "{error}");
}

#[test]
fn continue_session_forwards_the_calling_turn_images() {
    let fixture = Fixture::new();
    let mut start_request = fixture.request();
    start_request.params["subscription"] = serde_json::json!("none");
    let task = start(&fixture, &start_request);
    fixture.finish(&task, RuntimeTaskStatus::Completed);

    let turn = enqueue_parent_turn(&fixture, vec![image("follow-up.png")], None);
    let continue_request = ApiRequest::new(
        "session.child.continue",
        serde_json::json!({
            "parent_session_id": fixture.parent,
            "child_session_id": task.child_session_id,
            "prompt": "Use the screenshot",
            "created_from_turn_id": turn,
            "forward_current_turn_images": true,
            "subscription": "none",
        }),
    );
    let continued = start(&fixture, &continue_request);
    assert_eq!(
        child_turn_attachments(&fixture, &continued),
        vec![image("follow-up.png")]
    );
}

#[test]
fn proposal_shows_and_confirms_forwarded_images() {
    let fixture = Fixture::new();
    let turn = enqueue_parent_turn(
        &fixture,
        vec![image("proposal.png")],
        Some("web:attachment-test"),
    );
    let mut request = fixture.request();
    request.params["created_from_turn_id"] = serde_json::json!(turn);
    request.params["forward_current_turn_images"] = serde_json::json!(true);
    let proposal = dispatch_for_test(&fixture.state, &request).unwrap();
    assert_eq!(proposal["status"], "awaiting_user_start");
    assert_eq!(proposal["attachments"]["count"], 1);
    assert_eq!(proposal["attachments"]["names"][0], "proposal.png");

    let list = dispatch_for_test(
        &fixture.state,
        &ApiRequest::new(
            "session.child.proposal.list",
            serde_json::json!({"parent_session_id": fixture.parent}),
        ),
    )
    .unwrap();
    assert_eq!(list["proposals"][0]["attachments"]["count"], 1);
    assert_eq!(
        list["proposals"][0]["attachments"]["names"][0],
        "proposal.png"
    );

    let task: ChildSessionTask = serde_json::from_value(
        dispatch_for_test(
            &fixture.state,
            &ApiRequest::new(
                "session.child.proposal.start",
                serde_json::json!({
                    "parent_session_id": fixture.parent,
                    "proposal_id": request.request_id,
                }),
            ),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        child_turn_attachments(&fixture, &task),
        vec![image("proposal.png")]
    );
}

#[test]
fn dependency_wait_keeps_forwarded_images_after_parent_completion() {
    let fixture = Fixture::new();
    let mut first_request = fixture.request();
    first_request.params["title"] = serde_json::json!("Prerequisite");
    first_request.params["subscription"] = serde_json::json!("none");
    let prerequisite = start(&fixture, &first_request);

    let turn = enqueue_parent_turn(&fixture, vec![image("waited.png")], None);
    let second_request = ApiRequest::new(
        "session.child.start",
        serde_json::json!({
            "parent_session_id": fixture.parent,
            "title": "Dependent",
            "prompt": "Use the deferred screenshot",
            "created_from_turn_id": turn,
            "forward_current_turn_images": true,
            "depends_on": [prerequisite.assignment_id],
            "subscription": "none",
        }),
    );
    let dependent = start(&fixture, &second_request);
    assert!(dependent.child_turn_id.is_none());

    // The parent Turn finishes while the dependency still waits. The retention
    // marker must keep the source images alive for the later enqueue.
    let task_id = Uuid::new_v4();
    assert!(fixture.state.sessions.bind_task(turn, task_id).unwrap());
    fixture
        .state
        .sessions
        .complete_task(task_id, RuntimeTaskStatus::Completed, None)
        .unwrap();
    assert!(turn_retention_required(&fixture.root, turn));
    fixture.finish(&prerequisite, RuntimeTaskStatus::Completed);
    // The first tick records the dependency result; the next tick admits the
    // dependent now that its prerequisite is complete.
    reconcile::tick(&fixture.state).unwrap();

    let prepared = fixture.get(dependent.assignment_id);
    assert_eq!(prepared.status, ChildSessionTaskStatus::Queued);
    assert_eq!(
        child_turn_attachments(&fixture, &prepared),
        vec![image("waited.png")]
    );
}

#[test]
fn retry_reuses_forwarded_images_after_parent_completion() {
    let fixture = Fixture::new();
    let turn = enqueue_parent_turn(&fixture, vec![image("retry.png")], None);
    let mut request = fixture.request();
    request.params["created_from_turn_id"] = serde_json::json!(turn);
    request.params["forward_current_turn_images"] = serde_json::json!(true);
    request.params["subscription"] = serde_json::json!("none");
    let task = start(&fixture, &request);

    let parent_task = Uuid::new_v4();
    assert!(fixture.state.sessions.bind_task(turn, parent_task).unwrap());
    fixture
        .state
        .sessions
        .complete_task(parent_task, RuntimeTaskStatus::Completed, None)
        .unwrap();
    fixture.finish(&task, RuntimeTaskStatus::Failed);
    let failed = fixture.get(task.assignment_id);
    let revision = failed.result.as_ref().unwrap().revision;

    let retried: ChildSessionTask = serde_json::from_value(
        dispatch_for_test(
            &fixture.state,
            &ApiRequest::new(
                "session.child.retry",
                serde_json::json!({
                    "parent_session_id": fixture.parent,
                    "assignment_id": task.assignment_id,
                    "expected_result_revision": revision,
                }),
            ),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        child_turn_attachments(&fixture, &retried),
        vec![image("retry.png")]
    );
}

#[test]
fn forwarding_validation_rejects_bad_references() {
    use willdeep_runtime_protocol::child_session::validate_attachment_refs;
    assert!(validate_attachment_refs(&["a".repeat(64)]).is_ok());
    assert!(validate_attachment_refs(&["A".repeat(64)]).is_err());
    assert!(validate_attachment_refs(&["a".repeat(63)]).is_err());
    assert!(validate_attachment_refs(&["g".repeat(64)]).is_err());
    assert!(validate_attachment_refs(&["a".repeat(64), "a".repeat(64)]).is_err());
    let too_many = (0..13)
        .map(|index| format!("{index:064x}"))
        .collect::<Vec<_>>();
    assert!(validate_attachment_refs(&too_many).is_err());
}

#[test]
fn non_vision_targets_are_refused_unless_someim_can_fall_back() {
    use willdeep_core::ProviderKind;
    assert!(!forwarded_images_supported(
        ProviderKind::OpenAiCompatible,
        Some(false)
    ));
    assert!(forwarded_images_supported(
        ProviderKind::SomeIm,
        Some(false)
    ));
    assert!(forwarded_images_supported(
        ProviderKind::OpenAiCompatible,
        Some(true)
    ));
    // Unknown capability keeps the pre-existing behavior for native providers.
    assert!(forwarded_images_supported(ProviderKind::Anthropic, None));
}
