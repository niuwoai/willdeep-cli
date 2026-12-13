use super::super::tests::{NOW, digest, project_visible, snapshot, task, turn};
use super::*;
use willdeep_core::{Message, ToolCall, checkpoint::CheckpointMetadata};
use willdeep_runtime_protocol::PendingQuestion;

fn finished_reply() -> (RuntimeTask, RuntimeTurn, Session) {
    let mut session = Session::new("/project".into(), None, "test");
    let mut task = task(Some(session.id), TaskStatus::Partial);
    task.event_start_sequence = 10;
    let mut turn = turn(&task, TurnStatus::Partial);
    let old = ToolCall {
        id: "old".into(),
        name: "run_command".into(),
        arguments: "{}".into(),
    };
    let current = ToolCall {
        id: "current".into(),
        ..old.clone()
    };
    let mut request = Message::user("next");
    request.runtime_turn_id = Some(turn.id);
    session.messages = vec![
        Message::assistant("", vec![old.clone()]),
        Message::tool(&old, "[willdeep-unknown-tool-effect]"),
        Message::host_instruction("new input"),
        request,
        Message::assistant("", vec![current.clone()]),
        Message::tool(&current, "result"),
        Message::assistant("reply", vec![]),
    ];
    session.execution_checkpoint = Some(CheckpointMetadata {
        status: CheckpointStatus::Partial,
        pending_call_ids: vec![old.id],
        verification_baseline: Some("baseline".into()),
        ..Default::default()
    });
    turn.message_start = Some(2);
    turn.message_end = Some(session.messages.len());
    (task, turn, session)
}

fn output(task: &RuntimeTask, payload: serde_json::Value) -> RuntimeEvent {
    RuntimeEvent {
        sequence: task.event_start_sequence + 1,
        timestamp: NOW,
        kind: "task.output".into(),
        message: format!("task_id={} {payload}", task.id),
    }
}

#[test]
fn unverified_reply_with_only_historical_unknown_effect_is_not_actionable_in_either_view() {
    let (task, turn, session) = finished_reply();
    let id = session.id;
    let digests = [digest(id, "/project")];
    let mut old = task.clone();
    old.id = Uuid::new_v4();
    old.turn_id = None;
    old.created_at -= 1;
    let mut data = snapshot(vec![old, task.clone()]);
    let latest = HashMap::from([(id, Some(turn))]);
    let candidates = candidates(&data, &latest, NOW);
    assert_eq!(candidates.len(), 1);
    let reply = candidates[0];
    let mut receipts = reply.expected_receipts(&session).unwrap();
    let event = output(
        &task,
        serde_json::json!({
            "type": "partial", "stop_reason": "unverified",
            "session_id": id, "execution_session_id": id
        }),
    );
    assert_eq!(reply.output(&event, &mut receipts), Some(false));
    let tool = output(
        &task,
        serde_json::json!({"type":"tool_completed", "is_error":false, "id":"current"}),
    );
    assert_eq!(reply.output(&tool, &mut receipts), None);
    assert_eq!(reply.output(&event, &mut receipts), Some(true));
    exclude(&mut data, &HashSet::from([reply.task]));
    assert!(aggregate_attention(&data, &project_visible(&digests), &latest, NOW).is_empty());
    let visible = visible_sessions_all(&digests, &["/project".into()]);
    assert!(
        aggregate_workspace_attention(&data, &visible, &HashMap::new(), &latest, NOW).is_empty()
    );
    assert_eq!(
        session.execution_checkpoint.unwrap().pending_call_ids,
        ["old"]
    );
}

#[test]
fn partial_with_current_work_or_missing_provenance_stays_actionable() {
    let (task, turn, session) = finished_reply();
    let candidate = Candidate::new(&task, &turn).unwrap();
    let changes: [fn(&mut Session); 10] = [
        |s: &mut Session| {
            s.execution_checkpoint
                .as_mut()
                .unwrap()
                .pending_call_ids
                .push("current".into())
        },
        |s: &mut Session| {
            s.execution_checkpoint
                .as_mut()
                .unwrap()
                .pending_call_ids
                .push("unknown".into())
        },
        |s: &mut Session| {
            s.execution_checkpoint
                .as_mut()
                .unwrap()
                .required_verifications
                .push("test".into())
        },
        |s: &mut Session| {
            s.execution_checkpoint
                .as_mut()
                .unwrap()
                .completion_scope_uncertain = true
        },
        |s: &mut Session| s.execution_checkpoint = None,
        |s: &mut Session| s.goal = Some("goal".into()),
        |s: &mut Session| s.compression_generation += 1,
        |s: &mut Session| s.messages[3].runtime_turn_id = None,
        |s: &mut Session| s.messages[5].tool_call_id = None,
        |s: &mut Session| s.messages[6].content.clear(),
    ];
    for change in changes {
        let mut altered = session.clone();
        change(&mut altered);
        assert!(candidate.expected_receipts(&altered).is_none());
    }
    for reason in ["incomplete", "max_turns", "budget_limited"] {
        let event = output(
            &task,
            serde_json::json!({
                "type": "partial", "stop_reason": reason,
                "session_id": session.id, "execution_session_id": session.id,
                "text": "finished unverified"
            }),
        );
        assert_eq!(candidate.output(&event, &mut HashSet::new()), Some(false));
    }
    let failed = output(
        &task,
        serde_json::json!({"type": "tool_completed", "is_error": true}),
    );
    assert_eq!(candidate.output(&failed, &mut HashSet::new()), Some(false));
    let foreign = output(
        &task,
        serde_json::json!({
            "type":"partial", "stop_reason":"unverified", "session_id":session.id,
            "execution_session_id":Uuid::new_v4()
        }),
    );
    assert_eq!(candidate.output(&foreign, &mut HashSet::new()), Some(false));
}

#[test]
fn live_turn_gate_and_failure_are_never_candidates() {
    let (task, turn, session) = finished_reply();
    let mut data = snapshot(vec![task.clone()]);
    let latest = HashMap::from([(session.id, Some(turn))]);
    data.sessions[0].active_turn_id = task.turn_id;
    assert!(candidates(&data, &latest, NOW).is_empty());
    data.sessions[0].active_turn_id = None;
    data.tasks[0].exit_code = Some(1);
    assert!(candidates(&data, &latest, NOW).is_empty());
    data.tasks[0].exit_code = None;
    data.questions.push(PendingQuestion {
        task_id: task.id,
        id: Uuid::new_v4(),
        parked: true,
        question: "question".into(),
        options: vec![],
        multi_select: false,
        created_at: NOW,
    });
    assert!(candidates(&data, &latest, NOW).is_empty());
}
