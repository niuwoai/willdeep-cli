use super::*;
use willdeep_runtime_protocol::TurnStatus;

fn turn(status: TurnStatus) -> RuntimeTurn {
    RuntimeTurn {
        execution_session_id: None,
        id: uuid::Uuid::new_v4(),
        session_id: uuid::Uuid::new_v4(),
        request_id: uuid::Uuid::new_v4(),
        queue_sequence: 1,
        status,
        active_task_id: None,
        attempts: 0,
        created_at: 1,
        started_at: None,
        completed_at: None,
        message_start: None,
        message_end: None,
        message_generation: 0,
        workspace_checkpoint: None,
    }
}

fn message(receipt: &RuntimeTurn, text: &str) -> QueuedTurnMessage {
    QueuedTurnMessage {
        id: receipt.id,
        session_id: receipt.session_id,
        text: text.into(),
        text_preview: text.into(),
        can_edit: true,
        image_count: 1,
        text_attachment_count: 1,
        held: false,
        delivery_uncertain: false,
        priority_requested: false,
        independence_confirmed: false,
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn acknowledged_send_now_closes_only_the_original_panel_even_if_items_remain() {
    for remaining in [false, true] {
        let mut app = App::new(Vec::new(), Language::ZhCn);
        app.input.insert("草稿");
        app.focus = FocusPane::Sidebar;
        let own = turn(TurnStatus::Queued);
        app.echo_runtime_submission("priority message", &own, true, None);
        let mut selected = message(&own, "priority message");
        selected.held = true;
        app.sync_runtime_queue(vec![selected.clone()]);
        app.open_prompt_queue();
        selected.held = false;
        selected.priority_requested = true;
        let rest = if remaining {
            vec![message(&turn(TurnStatus::Queued), "next")]
        } else {
            vec![]
        };
        let mut items = vec![selected];
        items.extend(rest.clone());
        finish_queue_update(&mut app, QueueAction::SendNow, items);
        app.sync_runtime_queue(rest.clone());
        assert!(
            app.prompt_queue.is_none(),
            "a successful S must not leave a 0/0 dialog"
        );
        assert!(app.focus == FocusPane::Prompt);
        assert_eq!(app.input.text(), "草稿");
        assert_eq!(app.queued_prompts.len(), rest.len());
        assert!(
            app.pending_runtime_echoes[0].is_pending(),
            "priority is not delivery"
        );
        app.open_prompt_queue();
        app.note_runtime_input_started(own.id, "priority message");
        assert!(
            app.prompt_queue.is_some(),
            "late events must not dismiss a new panel"
        );
        finish_queue_update(&mut app, QueueAction::Remove, vec![]);
        assert!(app.prompt_queue.is_some());
    }
}

#[tokio::test]
async fn unconfirmed_send_now_keeps_panel_draft_and_pending_message() {
    let home = std::env::temp_dir().join(format!("offline-queue-{}", uuid::Uuid::new_v4()));
    let session = Session::new(home.clone(), None, "");
    let mut app = App::new(Vec::new(), Language::ZhCn);
    app.input.insert("draft");
    let mut own = turn(TurnStatus::Queued);
    own.session_id = session.id;
    app.echo_runtime_submission("pending", &own, false, None);
    app.sync_runtime_queue(vec![message(&own, "pending")]);
    app.open_prompt_queue();
    assert!(handle_key(key(KeyCode::Char('s')), &mut app, &session, &home).await);
    let panel = app.prompt_queue.as_ref().unwrap();
    assert!(panel.status.as_deref().unwrap().contains("操作未确认"));
    assert_eq!(app.input.text(), "draft");
    assert_eq!(app.queued_prompts[0].remote.as_ref().unwrap().id, own.id);
    assert!(app.pending_runtime_echoes[0].is_pending());
}

#[tokio::test]
async fn live_turn_reconciles_only_missing_ids_with_a_saved_user_message() {
    let root = std::env::temp_dir().join(format!("queue-live-{}", uuid::Uuid::new_v4()));
    let store = SessionStore::new(&root);
    let mut session = Session::new(root.clone(), None, "");
    let mut app = App::new(Vec::new(), Language::En);
    app.begin_turn(true, "working".into());
    app.open_prompt_queue();
    let mut messages = vec![];
    for i in 0..3 {
        let mut own = turn(TurnStatus::Queued);
        own.session_id = session.id;
        app.echo_runtime_submission("same", &own, false, None);
        let mut message = match i {
            0 => Message::user("edited in another client"),
            1 => Message::user("same"),
            _ => Message::host_instruction("same"),
        };
        message.runtime_turn_id = Some(own.id);
        session.messages.push(message);
        messages.push(own);
    }
    store.save(&mut session).unwrap();
    let ids = delivery_echo::missing_receipts(
        store,
        session.id,
        app.pending_queue_ids(),
        &messages[1..2],
    )
    .await
    .unwrap();
    assert_eq!(
        ids,
        BTreeMap::from([(messages[0].id, "edited in another client".to_owned())])
    );
    app.reconcile_in_turn(&ids);
    app.reconcile_in_turn(&ids);
    app.reconcile_runtime_deliveries(&messages);
    assert_eq!(app.queued_user_records(), BTreeSet::from([1, 2]));
    assert_eq!(app.transcript[0], "You: edited in another client");
    assert_eq!(app.transcript.len(), 3);
    assert!(app.prompt_queue.is_some());
    assert!(app.running);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn in_turn_checkpoint_clears_priority_and_queue_hint_without_a_standalone_turn() {
    let root = std::env::temp_dir().join(format!("queue-receipt-{}", uuid::Uuid::new_v4()));
    let store = SessionStore::new(&root);
    let mut session = Session::new(root.clone(), None, "");
    session.runtime_managed = true;
    let mut app = App::new(Vec::new(), Language::ZhCn);
    app.transcript_width = 100;
    let mut own = turn(TurnStatus::Queued);
    own.session_id = session.id;
    app.echo_runtime_submission("identical", &own, false, None);
    let mut priority = message(&own, "identical");
    priority.priority_requested = true;
    app.sync_runtime_queue(vec![priority.clone()]);
    app.sync_runtime_queue(vec![]);
    app.reconcile_runtime_deliveries(&[]);
    let mut other = Message::user("identical");
    other.runtime_turn_id = Some(uuid::Uuid::new_v4());
    session.messages.push(other);
    store.save(&mut session).unwrap();
    runtime_ui::sync_runtime_session(&mut app, &mut session, &store).unwrap();
    app.prepare_transcript_frame();
    assert!(app.transcript_rows.iter().any(|row| row.contains("Ctrl+Q")));
    let mut delivered = Message::user("updated elsewhere");
    delivered.runtime_turn_id = Some(own.id);
    store
        .update(session.id, |saved| saved.messages.push(delivered))
        .unwrap();
    runtime_ui::sync_runtime_session(&mut app, &mut session, &store).unwrap();
    app.sync_runtime_queue(vec![priority]);
    app.prepare_transcript_frame();
    assert!(!app.transcript_rows.iter().any(|row| row.contains("Ctrl+Q")));
    assert_eq!(app.transcript, ["You: updated elsewhere"]);
    assert!(app.queued_prompts.is_empty());
    assert!(!app.pending_runtime_echoes[0].needs_reconciliation());
    assert!(app.pending_runtime_echoes[0].status.outcome().is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn first_start_event_corrects_cross_client_edits_after_a_turn_snapshot() {
    for status in [TurnStatus::Running, TurnStatus::Completed] {
        let mut app = App::new(Vec::new(), Language::En);
        let mut turn = turn(TurnStatus::Queued);
        app.echo_runtime_submission("draft", &turn, false, None);
        turn.status = status;
        app.reconcile_runtime_deliveries(std::slice::from_ref(&turn));
        let previous = app.pending_runtime_echoes[0].status;
        app.note_runtime_input_started(turn.id, "edited elsewhere");
        app.note_runtime_input_started(turn.id, "stale replay");
        assert_eq!(app.transcript.len(), 1);
        assert!(app.transcript[0].ends_with("edited elsewhere"));
        assert_eq!(app.pending_runtime_echoes[0].status, previous);
    }
}

#[test]
fn restarted_runtime_can_requeue_started_input_only_with_matching_evidence() {
    let mut app = App::new(Vec::new(), Language::En);
    let mut turn = turn(TurnStatus::Queued);
    app.echo_runtime_submission("first", &turn, false, None);
    app.note_runtime_input_started(turn.id, "first");
    app.runtime_event_cursor = 10;
    let mut session = Session::new(std::env::temp_dir(), None, "restarted");
    session.id = turn.session_id;
    let foreign = crate::daemon::RemoteRuntimeEvent {
        sequence: 11,
        timestamp: 0,
        visible: true,
        session_id: Some(uuid::Uuid::new_v4()),
        kind: "task.output".into(),
        message: "unrelated".into(),
    };
    runtime_ui::apply_runtime_events(
        &mut app,
        vec![foreign],
        &mut session,
        &SessionStore::new(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string())),
    )
    .unwrap();
    assert_eq!(app.runtime_event_cursor, 11);
    let snapshot = |app: &mut App, turn: &RuntimeTurn| {
        app.sync_queue_snapshot(
            vec![message(turn, "recovered")],
            std::slice::from_ref(turn),
            Some(10),
        );
        app.reconcile_runtime_deliveries(std::slice::from_ref(turn));
    };
    snapshot(&mut app, &turn);
    assert!(app.queued_prompts.is_empty());
    turn.attempts = 1;
    turn.message_start = Some(1);
    snapshot(&mut app, &turn);
    assert!(app.queued_prompts.is_empty());
    turn.message_start = None;
    app.sync_queue_snapshot(
        vec![message(&turn, "stale")],
        std::slice::from_ref(&turn),
        Some(9),
    );
    assert!(app.queued_prompts.is_empty());
    app.sync_queue_snapshot(vec![message(&turn, "stale")], &[], Some(10));
    assert!(app.queued_prompts.is_empty());
    app.sync_runtime_queue(vec![message(&turn, "stale")]);
    assert!(app.queued_prompts.is_empty());
    assert_eq!(app.transcript, ["You: first"]);
    snapshot(&mut app, &turn);
    assert_eq!(app.queued_prompts.len(), 1);
    assert_eq!(app.queued_prompts[0].remote.as_ref().unwrap().id, turn.id);
    assert_eq!(app.queued_user_records(), BTreeSet::from([0]));
    assert_eq!(app.transcript, ["You: recovered"]);
    app.note_runtime_input_started(turn.id, "recovered");
    app.sync_runtime_queue(vec![]);
    turn.status = TurnStatus::Completed;
    app.reconcile_runtime_deliveries(std::slice::from_ref(&turn));
    turn.status = TurnStatus::Queued;
    snapshot(&mut app, &turn);
    assert!(app.queued_prompts.is_empty());
    assert_eq!(app.transcript.len(), 1);
}

#[test]
fn unconfirmed_submission_retains_editor_cursor_attachments_and_request_key() {
    let mut app = App::new(Vec::new(), Language::En);
    app.input.insert("keep cursor");
    app.input.left();
    app.composer_expanded = true;
    let image = encode_clipboard_image(1, 1, vec![255, 0, 0, 255]).unwrap();
    let note = DraftAttachment {
        id: uuid::Uuid::new_v4(),
        message: MessageAttachment::Text {
            name: "draft.txt".into(),
            content: "keep".into(),
        },
    };
    app.attachments = vec![image.clone(), note.clone()];
    let attachments = vec![image.message.clone(), note.message.clone()];
    let session_id = uuid::Uuid::new_v4();
    let request_id =
        submission_request_id(&mut app, "keep cursor", &attachments, session_id, false).unwrap();
    let (draft, expanded, row) = prepare_input_submission(&mut app, false);
    assert!(app.input.is_empty());
    assert_eq!(app.transcript[row], "You: ? keep cursor");
    finish_input_submission(
        &mut app,
        draft,
        expanded,
        row,
        false,
        &Err(anyhow::anyhow!("receipt lost after acceptance")),
    );
    assert!(app.composer_expanded);
    assert_eq!(
        app.attachments
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        vec![image.id, note.id]
    );
    assert_eq!(app.transcript[row], "You: ? keep cursor");
    assert!(
        app.notice
            .as_deref()
            .unwrap()
            .contains("Submission unconfirmed")
    );
    assert_eq!(app.pending_runtime_echoes[0].request_id, request_id);
    assert!(app.pending_runtime_echoes[0].needs_reconciliation());
    assert!(!app.transcript[row].contains("not sent"));
    assert_eq!(
        submission_request_id(&mut app, "keep cursor", &attachments, session_id, false).unwrap(),
        request_id
    );
    app.input.insert("!");
    assert_eq!(app.input.text(), "keep curso!r");
}

#[test]
fn queueing_a_supplement_keeps_reading_mode_on_success_and_failure() {
    for succeeds in [true, false] {
        let mut app = App::new(vec!["history".into()], Language::En);
        app.follow_bottom = false;
        app.scroll_from_bottom = 10;
        app.input.insert("supplement");
        let (draft, expanded, row) = prepare_input_submission(&mut app, false);
        assert!(!app.follow_bottom);
        let result = if succeeds {
            Ok(turn(TurnStatus::Queued))
        } else {
            Err(anyhow::anyhow!("lost receipt"))
        };
        finish_input_submission(&mut app, draft, expanded, row, false, &result);
        assert!(!app.follow_bottom);
    }
}

#[test]
fn success_uses_the_real_queued_running_or_completed_receipt_and_exact_record() {
    for status in [
        TurnStatus::Queued,
        TurnStatus::Running,
        TurnStatus::Completed,
    ] {
        let mut app = App::new(Vec::new(), Language::En);
        app.input.insert("accepted");
        app.attachments.push(DraftAttachment {
            id: uuid::Uuid::new_v4(),
            message: MessageAttachment::Text {
                name: "attached.txt".into(),
                content: "retained".into(),
            },
        });
        let (draft, expanded, row) = prepare_input_submission(&mut app, false);
        let recorded_at = app.message_times.time_at(row);
        let receipt = turn(status);
        finish_input_submission(&mut app, draft, expanded, row, false, &Ok(receipt.clone()));
        let echo = &app.pending_runtime_echoes[0];
        assert_eq!(echo.turn_id, receipt.id);
        assert_eq!(echo.request_id, receipt.request_id);
        assert_eq!(echo.record, Some(row));
        assert_eq!(app.message_times.time_at(row), recorded_at);
        assert_eq!(app.transcript_attachments[row].len(), 1);
        assert_eq!(
            app.notice.as_deref(),
            Some(echo.status.feedback(Language::En))
        );
        assert!(app.input.is_empty());
        assert!(app.attachments.is_empty());
        assert_eq!(app.last_turn_outcome, echo.status.outcome());
        assert!(app.transcript.iter().all(|row| !row.starts_with("System:")));
    }
}

#[test]
fn held_submission_keeps_its_attachment_and_does_not_claim_automatic_delivery() {
    let mut app = App::new(Vec::new(), Language::En);
    let session_id = uuid::Uuid::new_v4();
    let immediate = submission_request_id(&mut app, "later", &[], session_id, false).unwrap();
    let held = submission_request_id(&mut app, "later", &[], session_id, true).unwrap();
    assert_ne!(immediate, held);
    app.input.insert("later");
    app.attachments
        .push(encode_clipboard_image(1, 1, vec![255, 0, 0, 255]).unwrap());
    let (draft, expanded, row) = prepare_input_submission(&mut app, true);
    finish_input_submission(
        &mut app,
        draft,
        expanded,
        row,
        true,
        &Ok(turn(TurnStatus::Queued)),
    );
    assert_eq!(app.transcript[row], "You: later");
    assert!(app.queued_user_records().contains(&row));
    assert_eq!(app.transcript_attachments[row].len(), 1);
    assert!(
        app.notice
            .as_deref()
            .unwrap()
            .contains("will not auto-send")
    );
    assert!(app.awaiting_since.is_none());
}

#[test]
fn replayed_receipt_after_a_lost_response_reuses_the_existing_started_record() {
    let mut app = App::new(Vec::new(), Language::En);
    let receipt = turn(TurnStatus::Running);
    app.note_runtime_input_started(receipt.id, "accepted before timeout");
    app.input.insert("accepted before timeout");
    let (draft, expanded, row) = prepare_input_submission(&mut app, false);
    finish_input_submission(&mut app, draft, expanded, row, false, &Ok(receipt));
    assert_eq!(
        app.transcript
            .iter()
            .filter(|row| row.starts_with("You: "))
            .count(),
        1
    );
    assert_eq!(app.pending_runtime_echoes.len(), 1);
    assert_eq!(app.pending_runtime_echoes[0].record, Some(0));
}

#[test]
fn actual_output_events_keep_same_text_with_different_ids_and_replay_once() {
    let mut app = App::new(Vec::new(), Language::En);
    let own = turn(TurnStatus::Queued);
    app.echo_runtime_submission("same", &own, false, None);
    app.sync_runtime_queue(Vec::new());
    let other_id = uuid::Uuid::new_v4();
    for id in [other_id, own.id, own.id, other_id] {
        let event = serde_json::json!({"type":"queued_user_message", "turn_id":id, "text":"same"});
        runtime_ui::apply_runtime_output(&mut app, &format!("task {event}"));
    }
    assert_eq!(
        app.transcript
            .iter()
            .filter(|row| row.starts_with("You: "))
            .count(),
        2
    );
    assert_eq!(app.pending_runtime_echoes.len(), 2);
    assert!(
        app.pending_runtime_echoes
            .iter()
            .all(|echo| !echo.is_pending())
    );
    assert!(
        !app.running,
        "start input replay alone must not recreate a busy turn"
    );
}

#[test]
fn edit_conflicts_keep_original_id_expected_text_and_rewrite_without_local_send() {
    for conflict in ["claimed", "changed", "removed"] {
        let mut app = App::new(Vec::new(), Language::En);
        let receipt = turn(TurnStatus::Queued);
        let original = message(&receipt, "original");
        app.sync_runtime_queue(vec![original.clone()]);
        app.open_prompt_queue();
        app.handle_queue_key(key(KeyCode::Enter));
        app.prompt_queue
            .as_mut()
            .unwrap()
            .editor
            .as_mut()
            .unwrap()
            .insert(" rewrite");
        let current = match conflict {
            "changed" => vec![message(&receipt, "changed on mobile")],
            _ => Vec::new(),
        };
        if conflict == "claimed" {
            app.note_runtime_input_started(receipt.id, "original");
        }
        app.sync_runtime_queue(current);
        let before = app.transcript.clone();
        assert!(remote_edit_conflict(&app, &original).is_some());
        assert!(!app.handle_queue_key(key(KeyCode::Enter)));
        let panel = app.prompt_queue.as_ref().unwrap();
        assert_eq!(panel.remote_edit.as_ref().unwrap().id, original.id);
        assert_eq!(panel.remote_edit.as_ref().unwrap().text, "original");
        assert_eq!(panel.editor.as_ref().unwrap().text(), "original rewrite");
        assert!(panel.status.is_some());
        assert_eq!(app.transcript, before);
        assert!(app.input.is_empty());
    }
}

#[test]
fn updating_one_of_identical_remote_messages_preserves_both_attachment_slots() {
    let mut app = App::new(Vec::new(), Language::En);
    let first = turn(TurnStatus::Queued);
    let second = turn(TurnStatus::Queued);
    app.echo_runtime_submission("same", &first, false, None);
    app.echo_runtime_submission("same", &second, false, None);
    app.transcript_attachments[0] = vec![MessageAttachment::Text {
        name: "first.txt".into(),
        content: "first".into(),
    }];
    app.transcript_attachments[1] = vec![MessageAttachment::Text {
        name: "second.txt".into(),
        content: "second".into(),
    }];
    app.sync_runtime_queue(vec![message(&first, "changed"), message(&second, "same")]);
    assert!(app.transcript[0].ends_with("changed"));
    assert!(app.transcript[1].ends_with("same"));
    assert!(
        matches!(&app.transcript_attachments[0][0], MessageAttachment::Text { name, .. } if name == "first.txt")
    );
    assert!(
        matches!(&app.transcript_attachments[1][0], MessageAttachment::Text { name, .. } if name == "second.txt")
    );
}
