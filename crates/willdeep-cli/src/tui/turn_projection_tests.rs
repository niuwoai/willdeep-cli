use super::*;
use turn_status::TurnOutcome;

fn busy(runtime: bool) -> App {
    let mut app = App::new(vec!["You: investigate".into()], Language::En);
    app.begin_turn(runtime, "working".into());
    for index in 0..10 {
        app.note_narration(&format!("intermediate {index}"));
        app.note_tool_requested("read_file", Some(&format!("file-{index}")), None);
        app.note_tool_completed("read_file", None, None, false);
    }
    app
}

fn screen(app: &mut App) -> String {
    let backend = ratatui::backend::TestBackend::new(100, 32);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    let session = Session::new(std::path::PathBuf::from("/tmp"), None, "");
    draw(&mut terminal, app, &SkillCatalog::default(), &session).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .chunks(100)
        .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn alternating_steps_leave_only_the_live_step_then_the_complete_answer_in_both_layouts() {
    for mode in [crate::config::UiMode::Full, crate::config::UiMode::Compact] {
        for runtime in [true, false] {
            let mut app = busy(runtime);
            app.ui.mode = mode;
            let active = screen(&mut app);
            assert!(active.contains("file-9"), "{active}");
            assert!(
                !active.contains("intermediate") && !active.contains("file-8"),
                "{active}"
            );
            assert_eq!(app.display_transcript().sources, [Some(0), Some(20)]);
            let answer = "**Result**\n\ncomplete answer\n\n```rust\nlet value = 42;\n```";
            app.stream_transient(StreamKind::Reply, answer);
            assert!(screen(&mut app).contains("value = 42"));
            app.note_narration(answer);
            app.note_turn_outcome(TurnOutcome::Completed);
            app.note_reply(answer);
            app.append_turn_stats(None);
            app.finish_turn();
            let done = screen(&mut app);
            assert!(
                done.contains("complete answer") && done.contains("value = 42"),
                "{done}"
            );
            assert!(
                !done.contains("intermediate") && !done.contains("read_file"),
                "{done}"
            );
            assert_eq!(app.transcript.len(), 23);
            let view = app.display_transcript();
            assert_eq!(view.sources, [Some(0), Some(21), Some(22)]);
            assert_eq!(view.rows[1], format!("WillDeep: {answer}"));
            assert_eq!(view.index_of[4], 1);
            app.begin_turn(runtime, "next".into());
            assert!(!screen(&mut app).contains("intermediate"));
            app.toggle_tool_rows();
            assert_eq!(app.display_transcript().rows, app.transcript);
            app.toggle_tool_rows();
            app.search = Some(SearchState::default());
            app.search.as_mut().unwrap().editor.insert("file-3");
            assert_eq!(app.display_transcript().sources[8], Some(8));
            app.search = None;
            app.response_style = Some(willdeep_core::ResponseStyle::Detailed);
            assert!(screen(&mut app).contains("intermediate"));
        }
    }
}

#[test]
fn matching_runtime_history_restores_the_projection_and_rejects_stale_or_failed_receipts() {
    use crate::daemon::session_store::{RuntimeTurn, RuntimeTurnStatus};
    let mut session = Session::new(std::path::PathBuf::from("/tmp"), None, "");
    let turn_id = uuid::Uuid::new_v4();
    let mut user = Message::user("check");
    user.runtime_turn_id = Some(turn_id);
    let call = willdeep_core::types::ToolCall {
        id: "one".into(),
        name: "run_command".into(),
        arguments: "{}".into(),
    };
    session.messages = vec![
        Message::assistant("previous", vec![]),
        user,
        Message::assistant("working", vec![call.clone()]),
        Message::tool(&call, "exit_code: 0\n"),
        Message::assistant("verified", vec![]),
    ];
    let mut turn: RuntimeTurn = serde_json::from_value(serde_json::json!({
        "session_id": session.id, "id":turn_id, "request_id": uuid::Uuid::new_v4(),
        "status":"completed", "created_at":1, "completed_at":2, "attempts":1,
        "message_start":1, "message_end":5, "message_generation":session.compression_generation,
    }))
    .unwrap();
    let steps = |session: &Session, turn: &RuntimeTurn| {
        turn_projection::completed_messages(session, std::slice::from_ref(turn))
    };
    let history = plan_ui::project_session(
        &session.messages,
        None,
        Language::En,
        &steps(&session, &turn),
    );
    let mut app = App::new(history.rows, Language::En);
    app.turn_projection = history.projection;
    assert_eq!(
        app.display_transcript().rows,
        ["WillDeep: previous", "You: check", "WillDeep: verified"]
    );
    app.move_transcript_row_to_end(0);
    app.drop_transcript_row(0);
    assert_eq!(
        app.display_transcript().rows,
        ["WillDeep: verified", "WillDeep: previous"]
    );
    app.toggle_tool_rows();
    assert_eq!(app.display_transcript().rows, app.transcript);
    turn.status = RuntimeTurnStatus::Partial;
    assert!(steps(&session, &turn).is_empty());
    turn.status = RuntimeTurnStatus::Completed;
    turn.message_generation += 1;
    assert!(steps(&session, &turn).is_empty());
    turn.message_generation -= 1;
    // Runtime captured the start before the agent added its first system prompt.
    // The previous answer remains inside the recorded range but outside this turn.
    let mut first_run = session.clone();
    first_run.messages.insert(0, Message::system("system"));
    turn.message_end = Some(6);
    assert_eq!(steps(&first_run, &turn), BTreeSet::from([3, 4]));
    first_run.messages[2].runtime_turn_id = Some(uuid::Uuid::new_v4());
    assert!(steps(&first_run, &turn).is_empty());
    turn.message_end = Some(5);
    for (error, marker) in [
        ("tool error: unavailable", "✗"),
        ("exit_code: 1\n", "✗"),
        ("[willdeep-unknown-tool-effect] interrupted", "…"),
    ] {
        session.messages[3].content = error.to_owned();
        assert!(steps(&session, &turn).is_empty());
        let mut resumed = App::new(Vec::new(), Language::En);
        resumed.load_transcript(&session);
        assert!(
            resumed
                .display_transcript()
                .rows
                .contains(&format!("· {marker} run_command"))
        );
    }
    session.response_style = Some(willdeep_core::ResponseStyle::Detailed);
    app.load_transcript(&session);
    assert!(!app.concise_turn());
    app.toggle_tool_rows();
    assert_eq!(app.display_transcript().rows, app.transcript);
}

#[test]
fn runtime_receives_nonzero_command_exit_and_keeps_failed_row_after_success() {
    let mut app = busy(true);
    for event in [
        r#"task_id=test {"type":"tool_completed","id":"check","name":"run_command","is_error":false,"command_failed":true}"#,
        r#"task_id=test {"type":"completed","text":"final response"}"#,
    ] {
        runtime_ui::apply_runtime_output(&mut app, event);
    }
    let view = app.display_transcript().rows.join("\n");
    assert!(
        view.contains("✗ run_command") && view.contains("final response"),
        "{view}"
    );
    assert!(!view.contains("intermediate"), "{view}");
}

#[test]
fn abnormal_end_or_missing_answer_keeps_the_work_so_far() {
    for outcome in [
        None,
        Some(TurnOutcome::Failed),
        Some(TurnOutcome::Cancelled),
        Some(TurnOutcome::Interrupted),
        Some(TurnOutcome::Partial),
        Some(TurnOutcome::Completed),
    ] {
        let mut app = busy(false);
        if let Some(outcome) = outcome {
            app.note_turn_outcome(outcome);
        }
        app.note_reply(if outcome == Some(TurnOutcome::Completed) {
            ""
        } else {
            "unfinished"
        });
        app.finish_turn();
        assert!(
            app.display_transcript()
                .rows
                .iter()
                .any(|row| row.contains("intermediate 0"))
        );
    }
}

#[test]
fn errors_pending_commands_and_user_opened_rows_are_not_discarded() {
    let mut app = busy(true);
    app.expanded_tool_rows.insert(2);
    app.append_transcript("Error: unavailable".into());
    app.note_tool_requested("still_running", None, None);
    app.note_tool_requested("broken", None, None);
    app.note_tool_completed("broken", None, None, true);
    app.note_narration("conclusion");
    app.flush_held_narration();
    app.note_turn_outcome(TurnOutcome::Completed);
    assert_eq!(app.note_reply("conclusion"), None);
    app.finish_turn();
    let view = app.display_transcript().rows.join("\n");
    for text in [
        "file-0",
        "Error: unavailable",
        "… still_running",
        "✗ broken",
        "conclusion",
    ] {
        assert!(view.contains(text), "{view}");
    }
    assert!(!view.contains("intermediate"));
}
