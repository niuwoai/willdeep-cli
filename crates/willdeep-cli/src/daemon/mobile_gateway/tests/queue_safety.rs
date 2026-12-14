use super::*;

#[tokio::test]
async fn editing_preserves_attached_context_and_claimed_prompt() {
    let h = Harness::new();
    let session = h.session().await;
    let prefix = format!(
        "{}\n\ntrusted host context\n\n{}\n\n",
        willdeep_runtime_protocol::ATTACHED_CONTEXT_HEADER,
        willdeep_runtime_protocol::USER_MESSAGE_BOUNDARY
    );
    h.execute(
        "turn.submit",
        json!({"session_id":session,"turn_request_id":uuid::Uuid::new_v4(),
        "prompt":format!("{prefix}用户原文"),"attachments":[]}),
    )
    .await;
    let pending = h.state.sessions.queued_messages(session).unwrap();
    assert_eq!(pending[0].text, "用户原文");
    let mut gateway = h.gateway();
    let replies = phone(&mut gateway,json!({"id":uuid::Uuid::new_v4(),"type":"queue.update","session_id":session,
        "payload":{"action":"edit","message_id":pending[0].id,"text":"新内容","expected_text":"用户原文"}})).await;
    one(&replies, "ack");
    assert_eq!(
        h.state
            .sessions
            .claim_next(session)
            .unwrap()
            .unwrap()
            .request
            .prompt,
        format!("{prefix}新内容")
    );
}

#[tokio::test]
async fn queue_mutation_respects_drain_and_excludes_internal_wakes() {
    let h = Harness::new();
    let session = h.session().await;
    let (internal, _) = h
        .state
        .sessions
        .enqueue_turn(
            session,
            session_store::CreateRuntimeTurn {
                team_control: None,
                request_id: uuid::Uuid::new_v4(),
                prompt: "internal wake".into(),
                attachments: vec![],
                origin_client: Some("peer-wake:fixture".into()),
                defer_until_released: false,
            },
        )
        .unwrap();
    h.execute("turn.submit",json!({"session_id":session,"turn_request_id":uuid::Uuid::new_v4(),"prompt":"user","attachments":[]})).await;
    assert_eq!(h.state.sessions.queued_messages(session).unwrap().len(), 1);
    let mut gateway = h.gateway();
    *h.state.work_gate.write().await = true;
    one(
        &phone(
            &mut gateway,
            json!({"id":uuid::Uuid::new_v4(),"type":"queue.update","session_id":session,
        "payload":{"action":"clear"}}),
        )
        .await,
        "error",
    );
    assert_eq!(h.state.sessions.queued_messages(session).unwrap().len(), 1);
    *h.state.work_gate.write().await = false;
    one(
        &phone(
            &mut gateway,
            json!({"id":uuid::Uuid::new_v4(),"type":"queue.update","session_id":session,
        "payload":{"action":"clear"}}),
        )
        .await,
        "ack",
    );
    assert_eq!(
        h.state
            .sessions
            .get_turn(internal.id)
            .unwrap()
            .unwrap()
            .status,
        session_store::RuntimeTurnStatus::Queued
    );
    assert!(
        h.state
            .sessions
            .queued_messages(session)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn explicit_send_now_precedes_hidden_internal_wakeups() {
    let h = Harness::new();
    let session = h.session().await;
    h.state
        .sessions
        .enqueue_turn(
            session,
            session_store::CreateRuntimeTurn {
                team_control: None,
                request_id: uuid::Uuid::new_v4(),
                prompt: "internal".into(),
                attachments: vec![],
                origin_client: Some("peer-wake:fixture".into()),
                defer_until_released: false,
            },
        )
        .unwrap();
    h.execute("turn.submit",json!({"session_id":session,"turn_request_id":uuid::Uuid::new_v4(),"prompt":"urgent user","attachments":[]})).await;
    let id = h.state.sessions.queued_messages(session).unwrap()[0].id;
    let mut gateway = h.gateway();
    one(
        &phone(
            &mut gateway,
            json!({"id":uuid::Uuid::new_v4(),"type":"queue.update","session_id":session,
        "payload":{"action":"send_now","message_id":id}}),
        )
        .await,
        "ack",
    );
    assert_eq!(
        h.state
            .sessions
            .claim_next(session)
            .unwrap()
            .unwrap()
            .request
            .prompt,
        "urgent user"
    );
}

#[tokio::test]
async fn send_now_leaves_existing_approval_and_answer_waiters_pending() {
    use session_store::RuntimeTurnStatus;

    let h = Harness::new();
    for (kind, status, answer, resolution) in [
        (
            InteractionKind::Approval {
                description: "approve the original operation".into(),
                always_allow_available: false,
                task_allow_available: false,
                allow_delayed_review: false,
            },
            RuntimeTurnStatus::WaitingApproval,
            None,
            InteractionResolution::AllowOnce,
        ),
        (
            InteractionKind::Question {
                question: "answer the original question".into(),
                options: vec![],
                multi_select: false,
            },
            RuntimeTurnStatus::WaitingAnswer,
            Some("the operator answer"),
            InteractionResolution::Answer(Some("the operator answer".into())),
        ),
    ] {
        let session = h.session().await;
        let submit = |prompt| {
            h.execute(
                "turn.submit",
                json!({"session_id":session,"turn_request_id":uuid::Uuid::new_v4(),
            "prompt":prompt,"attachments":[]}),
            )
        };
        submit("original").await;
        let active = h.state.sessions.claim_next(session).unwrap().unwrap();
        let task = h.running_task(session).await;
        assert!(
            h.state
                .sessions
                .bind_task(active.metadata.id, task)
                .unwrap()
        );
        let mut receiver = h.state.tasks.create_interaction(task, kind).await.unwrap();
        let before = h.state.tasks.pending_interactions().await;
        assert_eq!(before.len(), 1);

        let next = submit("separate queued message").await;
        let mut gateway = h.gateway();
        one(
            &phone(
                &mut gateway,
                json!({"id":uuid::Uuid::new_v4(),"type":"queue.update","session_id":session,
            "payload":{"action":"send_now","message_id":next["id"]}}),
            )
            .await,
            "ack",
        );
        assert_eq!(h.state.tasks.pending_interactions().await, before);
        assert!(matches!(
            receiver.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            h.state
                .sessions
                .get_turn(active.metadata.id)
                .unwrap()
                .unwrap()
                .status,
            status
        );
        assert!(h.state.sessions.claim_next(session).unwrap().is_none());
        let queued = h.state.sessions.queued_messages(session).unwrap();
        assert_eq!(queued[0].id.to_string(), next["id"]);
        assert!(queued[0].priority_requested);
        assert!(!queued[0].independence_confirmed);

        let mut decision = json!({"id":before[0].id,"approved":true});
        if let Some(answer) = answer {
            decision["answer"] = json!(answer);
        }
        one(
            &phone(
                &mut gateway,
                json!({"id":uuid::Uuid::new_v4(),"type":"tool.decide","session_id":session,
            "payload":decision}),
            )
            .await,
            "tool.updated",
        );
        assert_eq!(receiver.await.unwrap(), resolution);
    }
}

#[tokio::test]
async fn send_now_preserves_held_attachments_and_wrapped_context_across_write_failure_and_reopen() {
    let h = Harness::new();
    let session = h.session().await;
    let mut gateway = h.gateway();
    h.execute(
        "turn.submit",
        json!({"session_id":session,"turn_request_id":uuid::Uuid::new_v4(),
        "prompt":"ordinary entry","attachments":[]}),
    )
    .await;
    let prompt = format!(
        "{}\n\ntrusted context\n\n{}\n\nread the attachment",
        willdeep_runtime_protocol::ATTACHED_CONTEXT_HEADER,
        willdeep_runtime_protocol::USER_MESSAGE_BOUNDARY
    );
    let attachments = vec![willdeep_core::MessageAttachment::Text {
        name: "note.txt".into(),
        content: "attachment contents".into(),
    }];
    let origin = Some("tui:fixture".to_owned());
    let priority = h
        .state
        .sessions
        .enqueue_turn(
            session,
            session_store::CreateRuntimeTurn {
                team_control: None,
                request_id: uuid::Uuid::new_v4(),
                prompt: prompt.clone(),
                attachments: attachments.clone(),
                origin_client: origin.clone(),
                defer_until_released: true,
            },
        )
        .unwrap()
        .0;
    let initial = h.state.sessions.queued_messages(session).unwrap();
    assert_eq!(initial[1].id, priority.id);
    assert!(initial[1].held);
    let path = crate::daemon::DaemonPaths::new(&h.state.home).runtime_sessions;
    let turns_path = path.with_file_name("turns.json");
    let backup = turns_path.with_extension("backup");
    std::fs::rename(&turns_path, &backup).unwrap();
    std::fs::create_dir(&turns_path).unwrap();
    let command = json!({"id":uuid::Uuid::new_v4(),"type":"queue.update","session_id":session,
        "payload":{"action":"send_now","message_id":priority.id}});
    one(&phone(&mut gateway, command.clone()).await, "error");
    assert_eq!(h.state.sessions.queued_messages(session).unwrap(), initial);
    std::fs::remove_dir(&turns_path).unwrap();
    std::fs::rename(backup, &turns_path).unwrap();

    // An explicit retry after checking the queue gets a new request identity.
    let mut command = command;
    command["id"] = json!(uuid::Uuid::new_v4());
    one(&phone(&mut gateway, command).await, "ack");
    let home = h.state.home.clone();
    drop(gateway);
    drop(h);
    let reopened = session_store::RuntimeSessionStore::open(path, &home).unwrap();
    let pending = reopened.queued_messages(session).unwrap();
    assert_eq!(pending[0].id, priority.id);
    assert!(!pending[0].held);
    assert!(pending[0].priority_requested);
    assert_eq!(pending[0].text_attachment_count, 1);
    assert_eq!(pending[1], initial[0]);
    let claimed = reopened.claim_next(session).unwrap().unwrap();
    assert_eq!(claimed.metadata.id, priority.id);
    assert_eq!(claimed.request.prompt, prompt);
    assert_eq!(claimed.request.attachments, attachments);
    assert_eq!(claimed.request.origin_client, origin);
    assert!(reopened.claim_next(session).unwrap().is_none());
}

#[tokio::test]
async fn racing_send_now_and_claim_respect_the_durable_owner() {
    let h = Harness::new();
    let session = h.session().await;
    let turn = h.execute("turn.submit",json!({"session_id":session,"turn_request_id":uuid::Uuid::new_v4(),"prompt":"user","attachments":[]})).await;
    let id = turn["id"].as_str().unwrap().parse().unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let store = h.state.sessions.clone();
    let start = barrier.clone();
    let claim = std::thread::spawn(move || {
        start.wait();
        store.claim_next(session).unwrap().unwrap()
    });
    barrier.wait();
    let mut gateway = h.gateway();
    let replies = phone(
        &mut gateway,
        json!({"id":uuid::Uuid::new_v4(),"type":"queue.update","session_id":session,
        "payload":{"action":"send_now","message_id":id}}),
    )
    .await;
    let claimed = claim.join().unwrap();
    let applied_before_claim = !of_type(&replies, "ack").is_empty();
    assert_eq!(
        of_type(&replies, "error").len(),
        usize::from(!applied_before_claim)
    );
    assert_eq!(claimed.metadata.id, id);
    assert_eq!(claimed.metadata.independent_requested, applied_before_claim);
    assert_eq!(
        h.state
            .sessions
            .get(session)
            .unwrap()
            .unwrap()
            .active_turn_id,
        Some(id)
    );
    assert!(
        h.state
            .sessions
            .queued_messages(session)
            .unwrap()
            .is_empty()
    );
    assert!(h.state.sessions.claim_next(session).unwrap().is_none());
}

#[tokio::test]
async fn racing_claim_and_remove_cannot_remove_a_started_turn() {
    let h = Harness::new();
    let session = h.session().await;
    h.execute("turn.submit",json!({"session_id":session,"turn_request_id":uuid::Uuid::new_v4(),"prompt":"user","attachments":[]})).await;
    let id = h.state.sessions.queued_messages(session).unwrap()[0].id;
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let store = h.state.sessions.clone();
    let start = barrier.clone();
    let claim = std::thread::spawn(move || {
        start.wait();
        store.claim_next(session).unwrap()
    });
    barrier.wait();
    let removed = h
        .state
        .sessions
        .update_turn_queue(&willdeep_runtime_protocol::UpdateTurnQueueParams {
            session_id: session,
            action: willdeep_runtime_protocol::QueueAction::Remove,
            message_id: Some(id),
            text: None,
            expected_text: None,
        })
        .is_ok();
    let claimed = claim.join().unwrap().is_some();
    assert_ne!(removed, claimed, "exactly one of remove or claim may win");
}
