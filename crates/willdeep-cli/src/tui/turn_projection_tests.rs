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
    assert_eq!(
        steps(&session, &turn),
        BTreeSet::from([2, 3]),
        "partial turn with a final answer folds ordinary intermediate steps on replay"
    );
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
    // Host instructions (e.g. verification/exploration guidance) inside a turn
    // must not block folding of ordinary intermediate steps on replay.
    let mut guided = session.clone();
    guided.messages.insert(
        4,
        Message::host_instruction("[exploration-guidance] wrap up"),
    );
    turn.message_end = Some(6);
    assert_eq!(steps(&guided, &turn), BTreeSet::from([2, 3, 4]));
    turn.message_end = Some(5);
    for (error, marker, expects_unfolded) in [
        ("tool error: unavailable", "✗", false),
        ("exit_code: 1\n", "✗", false),
        ("[willdeep-unknown-tool-effect] interrupted", "…", true),
    ] {
        session.messages[3].content = error.to_owned();
        assert_eq!(steps(&session, &turn).is_empty(), expects_unfolded);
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
    for (outcome, reply) in [
        (None, "unfinished"),
        (Some(TurnOutcome::Failed), "unfinished"),
        (Some(TurnOutcome::Cancelled), "unfinished"),
        (Some(TurnOutcome::Interrupted), "unfinished"),
        (Some(TurnOutcome::Partial), ""),
        (Some(TurnOutcome::Completed), ""),
    ] {
        let mut app = busy(false);
        if let Some(outcome) = outcome {
            app.note_turn_outcome(outcome);
        }
        app.note_reply(reply);
        app.finish_turn();
        assert!(
            app.display_transcript()
                .rows
                .iter()
                .any(|row| row.contains("intermediate 0")),
            "outcome={outcome:?}, reply={reply:?}"
        );
    }
}

#[test]
fn partial_turn_with_final_answer_folds_steps_and_aligns_divider_with_status() {
    let mut app = App::new(
        vec!["You: 那你能帮我加一个法语的吗？".into()],
        Language::ZhCn,
    );
    app.begin_turn(true, "工作中".into());
    for index in 0..8 {
        app.note_narration(&format!("中间过程说明 {index}"));
        app.note_tool_requested("read_file", Some(&format!("README-{index}.md")), None);
        app.note_tool_completed("read_file", None, None, false);
    }
    runtime_ui::apply_runtime_output(
        &mut app,
        r#"task_id=test {"type":"partial","stop_reason":"unverified","turns":4,"text":"已完成新增 README.fr.md 法语版并更新语言导航链接。"}"#,
    );

    let view = app.display_transcript().rows.join("\n");
    assert!(
        view.contains("已完成新增 README.fr.md"),
        "final conclusion must remain visible: {view}"
    );
    assert!(
        !view.contains("中间过程说明") && !view.contains("read_file"),
        "intermediate steps must fold behind final conclusion: {view}"
    );
    assert!(
        view.contains("── 本轮未完成 · 未通过自动验证"),
        "divider must match partial outcome and explain reason: {view}"
    );
    assert!(
        !view.contains("── 本轮结束"),
        "partial turn must never print a contradictory 本轮结束 divider: {view}"
    );
    let status = app.idle_turn_status();
    assert!(
        status.contains("本轮未完成") && status.contains("未通过自动验证"),
        "status bar must match divider: {status}"
    );

    // `/tools` still reveals every original step.
    app.toggle_tool_rows();
    let expanded = app.display_transcript().rows.join("\n");
    assert!(expanded.contains("中间过程说明 0") && expanded.contains("README-0.md"));
}

#[test]
fn out_of_order_runtime_task_completed_before_output_still_folds_steps() {
    let mut app = busy(true);
    // Simulate daemon `task.completed` settling `finish_turn()` before the
    // final `task.output {"type":"completed"}` arrives.
    app.note_turn_outcome(TurnOutcome::Completed);
    app.finish_turn();
    runtime_ui::apply_runtime_output(
        &mut app,
        r#"task_id=test {"type":"completed","text":"final answer after settlement"}"#,
    );
    let view = app.display_transcript().rows.join("\n");
    assert!(view.contains("final answer after settlement"), "{view}");
    assert!(
        !view.contains("intermediate") && !view.contains("read_file"),
        "out-of-order completion must still fold intermediate steps: {view}"
    );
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

#[test]
fn cancelled_runtime_turn_folds_earlier_tool_steps_on_replay_and_keeps_last_reply() {
    use crate::daemon::session_store::RuntimeTurn;
    let mut session = Session::new(std::path::PathBuf::from("/tmp"), None, "");
    let turn_id = uuid::Uuid::new_v4();
    let mut user = Message::user("run checks");
    user.runtime_turn_id = Some(turn_id);
    let call1 = willdeep_core::types::ToolCall {
        id: "c1".into(),
        name: "run_command".into(),
        arguments: "{}".into(),
    };
    let call2 = willdeep_core::types::ToolCall {
        id: "c2".into(),
        name: "get_job_output".into(),
        arguments: "{}".into(),
    };
    session.messages = vec![
        user,
        Message::assistant("polling 1", vec![call1.clone()]),
        Message::tool(&call1, "Background job started"),
        Message::assistant("polling 2", vec![call2.clone()]),
        Message::tool(&call2, "status: completed\nexit_code: 0"),
        Message::assistant("latest status before cancel", vec![]),
    ];
    let turn: RuntimeTurn = serde_json::from_value(serde_json::json!({
        "session_id": session.id, "id": turn_id, "request_id": uuid::Uuid::new_v4(),
        "status": "cancelled", "created_at": 1, "completed_at": 2, "attempts": 1,
        "message_start": 0, "message_end": 6, "message_generation": session.compression_generation,
    }))
    .unwrap();
    let steps = turn_projection::completed_messages(&session, std::slice::from_ref(&turn));
    assert_eq!(steps, BTreeSet::from([1, 2, 3, 4]));
    let history = plan_ui::project_session(&session.messages, None, Language::En, &steps);
    let mut app = App::new(history.rows, Language::En);
    app.turn_projection = history.projection;
    assert_eq!(
        app.display_transcript().rows,
        ["You: run checks", "WillDeep: latest status before cancel"]
    );
    app.toggle_tool_rows();
    let expanded = app.display_transcript().rows.join("\n");
    assert!(expanded.contains("polling 1") && expanded.contains("polling 2"));
}
