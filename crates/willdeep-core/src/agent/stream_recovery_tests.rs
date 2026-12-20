use super::*;
use crate::provider::{ProviderEvent, ProviderEventSink};
use crate::tools::ApprovalMode;
use crate::types::{Completion, Role, ToolDefinition};
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

struct Script {
    replies: Mutex<VecDeque<Result<Completion, ProviderError>>>,
    requests: Mutex<Vec<Vec<Message>>>,
    calls: AtomicUsize,
}

#[async_trait]
impl Provider for Script {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        unreachable!("event-aware entry required")
    }

    async fn complete_with_events(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
        events: &dyn ProviderEventSink,
    ) -> Result<Completion, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(messages.to_vec());
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected model call");
        if let Err(ProviderError::StreamInterrupted { partial, .. }) = &reply {
            events
                .emit(ProviderEvent::TextDelta(partial.content.clone()))
                .await;
            if let Some(usage) = &partial.usage {
                events.emit(ProviderEvent::Usage(usage.clone())).await;
            }
        }
        reply
    }
}

struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("stream-recovery-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn agent(
        &self,
        replies: Vec<Result<Completion, ProviderError>>,
        max_turns: usize,
        token_budget: Option<u64>,
    ) -> (Agent, Arc<Script>) {
        self.agent_with_window(replies, max_turns, token_budget, 32_000)
    }

    fn agent_with_window(
        &self,
        replies: Vec<Result<Completion, ProviderError>>,
        max_turns: usize,
        token_budget: Option<u64>,
        context_window: u64,
    ) -> (Agent, Arc<Script>) {
        let provider = Arc::new(Script {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        });
        let agent = Agent::new(
            provider.clone(),
            ToolRegistry::new(&self.0, ApprovalMode::FullAccess).unwrap(),
            AgentConfig {
                max_turns,
                token_budget,
                system_prompt: "test".into(),
                context_window,
            },
        );
        (agent, provider)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn completion(text: &str) -> Completion {
    Completion {
        reasoning: None,
        content: text.into(),
        tool_calls: Vec::new(),
        usage: Some(Usage {
            input_tokens: Some(4),
            output_tokens: Some(2),
            total_tokens: Some(6),
            ..Default::default()
        }),
        finish_reason: Some("stop".into()),
    }
}

fn interrupted() -> ProviderError {
    ProviderError::StreamInterrupted {
        source: Box::new(ProviderError::StreamEvent {
            detail: "provider emitted a stream error: internal_error: Internal server error".into(),
            retryable: true,
        }),
        partial: Box::new(completion("unfinished")),
    }
}

#[tokio::test]
async fn stream_recovery_continues_from_partial_text_and_accounts_both_calls() {
    let fixture = Fixture::new();
    let (agent, provider) = fixture.agent(
        vec![Err(interrupted()), Ok(completion("finished"))],
        3,
        None,
    );
    let attempts = Arc::new(AtomicU64::new(0));
    let outcome = agent
        .with_stream_recovery_counter(attempts.clone())
        .run("answer")
        .await
        .unwrap();
    assert_eq!(attempts.load(Ordering::Relaxed), 1);
    assert_eq!(outcome.final_text, "finished");
    assert_eq!((outcome.input_tokens, outcome.output_tokens), (8, 4));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    let requests = provider.requests.lock().unwrap();
    assert!(
        requests[1]
            .iter()
            .any(|m| m.role == Role::Assistant && m.content == "unfinished")
    );
    assert!(
        requests[1]
            .iter()
            .any(|m| m.content.contains("[stream-recovery]"))
    );
    assert!(
        !outcome
            .messages
            .iter()
            .any(|m| m.content.contains("[stream-recovery]"))
    );
}

#[tokio::test]
async fn stream_recovery_stops_after_two_recoveries_and_preserves_the_error() {
    let fixture = Fixture::new();
    let (agent, provider) = fixture.agent(
        vec![Err(interrupted()), Err(interrupted()), Err(interrupted())],
        10,
        None,
    );
    assert!(matches!(
        agent.run("answer").await,
        Err(AgentError::Provider(
            ProviderError::StreamInterrupted { .. }
        ))
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn stream_recovery_respects_remaining_turns_and_permanent_errors() {
    let fixture = Fixture::new();
    for error in [interrupted(), ProviderError::MissingApiKey] {
        let (agent, provider) = fixture.agent(vec![Err(error)], 1, None);
        assert!(matches!(
            agent.run("answer").await,
            Err(AgentError::Provider(_))
        ));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    }
    let (agent, provider) = fixture.agent(vec![Err(ProviderError::MissingApiKey)], 10, None);
    assert!(matches!(
        agent.run("answer").await,
        Err(AgentError::Provider(ProviderError::MissingApiKey))
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stream_recovery_does_not_spend_past_token_budget_or_unknown_usage() {
    let fixture = Fixture::new();
    let (agent, provider) = fixture.agent(vec![Err(interrupted())], 3, Some(6));
    assert!(matches!(
        agent.run("answer").await,
        Err(AgentError::TokenBudgetExceeded { .. })
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let mut error = interrupted();
    if let ProviderError::StreamInterrupted { partial, .. } = &mut error {
        partial.usage = None;
    }
    let (agent, provider) = fixture.agent(vec![Err(error)], 3, Some(100));
    assert!(matches!(
        agent.run("answer").await,
        Err(AgentError::TokenBudgetUsageUnknown)
    ));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stream_recovery_backoff_obeys_run_deadline() {
    let fixture = Fixture::new();
    let (agent, provider) = fixture.agent(vec![Err(interrupted())], 3, None);
    let outcome = agent
        .with_time_budget(Duration::from_millis(100))
        .run("answer")
        .await
        .unwrap();
    assert!(!outcome.stop_reason.is_complete());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert!(outcome.messages.iter().any(|m| m.content == "unfinished"));
}

#[tokio::test]
async fn stream_recovery_backoff_can_be_cancelled_without_another_request() {
    struct Waiting(tokio::sync::Notify);
    #[async_trait]
    impl EventSink for Waiting {
        async fn emit(&self, event: AgentEvent) {
            if matches!(
                event,
                AgentEvent::ProviderProgress(ProviderEvent::RetryWait { .. })
            ) {
                self.0.notify_one();
            }
        }
    }
    let fixture = Fixture::new();
    let (agent, provider) = fixture.agent(vec![Err(interrupted())], 3, None);
    let waiting = Arc::new(Waiting(tokio::sync::Notify::new()));
    let attempts = Arc::new(AtomicU64::new(0));
    let agent = agent
        .with_event_sink(waiting.clone())
        .with_stream_recovery_counter(attempts.clone());
    let mut run = Box::pin(agent.run("answer"));
    tokio::select! {
        _ = waiting.0.notified() => {}
        result = &mut run => panic!("run ended before recovery: {result:?}"),
    }
    drop(run);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(attempts.load(Ordering::Relaxed), 0);
}

fn truncated() -> Completion {
    let mut partial = completion("partial");
    partial.finish_reason = Some("length".into());
    partial
}

#[tokio::test]
async fn truncation_delivers_late_queue_input_once_and_retires_the_old_plan() {
    use crate::checkpoint::{CheckpointSink, RunCheckpoint};

    struct Queue {
        id: uuid::Uuid,
        provider: Arc<Script>,
        saved: AtomicUsize,
    }
    impl OperatorQueue for Queue {
        fn deliver(&self, commit: &mut QueuedInputCommit<'_>) -> Result<(), AgentError> {
            // A lost acknowledgement redelivers the same UUID at every boundary.
            if self.provider.calls.load(Ordering::SeqCst) >= 4 {
                commit(self.id, "only start the server")?;
                assert!(self.saved.load(Ordering::SeqCst) > 0);
            }
            Ok(())
        }
    }
    impl CheckpointSink for Queue {
        fn save(&self, snapshot: &RunCheckpoint) -> Result<(), String> {
            if snapshot
                .messages
                .iter()
                .any(|m| m.runtime_turn_id == Some(self.id))
            {
                self.saved.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }
    }
    let fixture = Fixture::new();
    let mut plan = completion("");
    plan.tool_calls.push(ToolCall {
        id: "plan".into(),
        name: "update_plan".into(),
        arguments: r#"{"steps":[{"id":"edit","title":"Edit the old page"}]}"#.into(),
    });
    let replies = std::iter::once(Ok(plan))
        .chain((0..6).map(|_| Ok(truncated())))
        .collect();
    let (agent, provider) = fixture.agent(replies, 9, None);
    let queue = Arc::new(Queue {
        id: uuid::Uuid::new_v4(),
        provider: provider.clone(),
        saved: 0.into(),
    });
    agent
        .instruction_inbox()
        .unwrap()
        .with_operator_queue(queue.clone())
        .unwrap();
    let outcome = agent
        .run_checkpointed(vec![], Message::user("edit the page"), Some(queue.as_ref()))
        .await
        .unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Incomplete);
    assert_eq!(outcome.turns, 7);
    let requests = provider.requests.lock().unwrap();
    assert!(
        requests[1]
            .last()
            .unwrap()
            .content
            .contains("<session-plan>")
    );
    for request in &requests[4..] {
        assert_eq!(
            request
                .iter()
                .filter(|m| m.runtime_turn_id == Some(queue.id))
                .count(),
            1
        );
        assert!(!request.last().unwrap().content.contains("<session-plan>"));
    }
}

#[tokio::test]
async fn basalt_overflow_tightens_to_the_window_or_conservative_fallback() {
    let fixture = Fixture::new();
    for (configured, expected) in [(262_144, 131_072), (131_072, 98_304)] {
        let error = ProviderError::Http {
            status: reqwest::StatusCode::BAD_REQUEST,
            body: "request exceeds the context window: prompt (129944 tokens) + max tokens (1870) exceeds the context (131072); Send a smaller max_tokens (at most 1120 here)".into(),
            retry_after: None,
        };
        let (agent, provider) =
            fixture.agent_with_window(vec![Err(error), Ok(completion("ok"))], 2, None, configured);
        assert_eq!(agent.run("answer").await.unwrap().final_text, "ok");
        assert_eq!(agent.effective_context_window(), expected);
        let requests = provider.requests.lock().unwrap();
        assert!(
            requests[1]
                .last()
                .unwrap()
                .content
                .contains(&format!("{expected} tokens"))
        );
    }
}

#[tokio::test]
async fn truncation_does_not_repost_after_an_intervening_status_query() {
    let fixture = Fixture::new();
    let board = Arc::new(crate::board::Board::in_memory());
    let post = |id: &str| ToolCall {
        id: id.into(),
        name: "board_post".into(),
        arguments: r#"{"kind":"fact","text":"checked"}"#.into(),
    };
    let mut first = completion("");
    first.tool_calls.push(post("first"));
    let mut mixed = completion("");
    mixed.tool_calls.push(post("second"));
    mixed.tool_calls.push(ToolCall {
        id: "status".into(),
        name: "tool_status".into(),
        arguments: "{}".into(),
    });
    let mut replay = completion("");
    replay.tool_calls.push(post("third"));
    let (mut agent, _) = fixture.agent(
        vec![
            Ok(first),
            Ok(truncated()),
            Ok(mixed),
            Ok(replay),
            Ok(completion("done")),
        ],
        5,
        None,
    );
    agent.tools = agent.tools.with_board(board.clone(), "parent");
    let result = agent.run("post once").await.unwrap();
    assert_eq!(board.read("observer", None).len(), 1);
    assert!(
        result
            .messages
            .iter()
            .any(|m| m.tool_call_id.as_deref() == Some("status")
                && !m.content.starts_with("tool error:"))
    );
}

#[tokio::test]
async fn truncation_respects_turn_token_and_content_filter_stops() {
    let fixture = Fixture::new();
    let (agent, _) = fixture.agent(vec![Ok(truncated())], 1, None);
    assert_eq!(
        agent.run("a").await.unwrap().stop_reason,
        AgentStopReason::MaxTurns
    );
    let (agent, _) = fixture.agent(vec![Ok(truncated()), Ok(truncated())], 9, Some(12));
    assert!(matches!(
        agent.run("b").await,
        Err(AgentError::TokenBudgetExceeded { used: 12, .. })
    ));
    let mut filtered = truncated();
    filtered.finish_reason = Some("content_filter".into());
    let (agent, _) = fixture.agent(vec![Ok(filtered)], 9, None);
    assert_eq!(
        agent.run("c").await.unwrap().stop_reason,
        AgentStopReason::Incomplete
    );
}

#[test]
fn recovery_requires_a_write_receipt_not_a_preview_or_read() {
    let saved = r#"{"files_touched":["module.ts"]}"#;
    assert!(stream_recovery::WriteRecovery::default().observe_write("file_changes", saved));
    assert!(!stream_recovery::WriteRecovery::default().observe_write("read_file", saved));
    assert!(
        !stream_recovery::WriteRecovery::default()
            .observe_write("file_changes", r#"{"files_touched":[]}"#)
    );
    assert!(!stream_recovery::WriteRecovery::default().observe_write("edit_file", "invalid"));
}

fn create_part(id: &str) -> Completion {
    let mut write = completion("");
    write.tool_calls.push(ToolCall {
        id: id.into(),
        name: "create_file".into(),
        arguments: serde_json::json!({"path":format!("{id}.ts"),"content":"export {};"})
            .to_string(),
    });
    write
}

#[tokio::test]
async fn queued_steering_retires_the_previous_requests_write_reserve() {
    use crate::checkpoint::{CheckpointSink, RunCheckpoint};

    struct LateInput(Arc<Script>, uuid::Uuid);
    impl OperatorQueue for LateInput {
        fn deliver(&self, commit: &mut QueuedInputCommit<'_>) -> Result<(), AgentError> {
            if self.0.calls.load(Ordering::SeqCst) > MAX_INCOMPLETE_RESPONSES {
                commit(self.1, "stop writing and explain")?;
            }
            Ok(())
        }
    }
    impl CheckpointSink for LateInput {
        fn save(&self, _: &RunCheckpoint) -> Result<(), String> {
            Ok(())
        }
    }

    let fixture = Fixture::new();
    let mut script = vec![Ok(create_part("previous"))];
    script.extend((0..2 * MAX_INCOMPLETE_RESPONSES).map(|_| Ok(truncated())));
    let (agent, provider) = fixture.agent(script, 12, None);
    let queue = Arc::new(LateInput(provider.clone(), uuid::Uuid::new_v4()));
    agent
        .instruction_inbox()
        .unwrap()
        .with_operator_queue(queue.clone())
        .unwrap();
    let result = agent
        .run_checkpointed(vec![], Message::user("write parts"), Some(queue.as_ref()))
        .await
        .unwrap();
    assert_eq!(result.stop_reason, AgentStopReason::Incomplete);
    assert_eq!(result.turns, 1 + 2 * MAX_INCOMPLETE_RESPONSES);
    let requests = provider.requests.lock().unwrap();
    assert!(
        requests[MAX_INCOMPLETE_RESPONSES]
            .iter()
            .any(|m| m.content.contains("[write-recovery]"))
    );
    for request in &requests[1 + MAX_INCOMPLETE_RESPONSES..] {
        assert_eq!(
            request
                .iter()
                .filter(|m| m.runtime_turn_id == Some(queue.1))
                .count(),
            1
        );
        assert!(
            !request
                .iter()
                .any(|m| m.content.contains("[write-recovery]"))
        );
    }
}

#[tokio::test]
async fn failed_create_and_empty_promises_do_not_buy_length_retries() {
    let fixture = Fixture::new();
    std::fs::write(fixture.0.join("existing.ts"), "original").unwrap();
    let (agent, _) = fixture.agent(
        vec![
            Ok(truncated()),
            Ok(create_part("existing")),
            Ok(truncated()),
            Ok(truncated()),
        ],
        9,
        None,
    );
    let result = agent.run("create a new file").await.unwrap();
    assert_eq!(result.stop_reason, AgentStopReason::Incomplete);
    assert_eq!(result.turns, 1 + MAX_INCOMPLETE_RESPONSES);
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("existing.ts")).unwrap(),
        "original"
    );

    let mut script = vec![Ok(create_part("landed"))];
    script.extend((0..MAX_INCOMPLETE_RESPONSES).map(|_| Ok(completion("我会写完剩余模块。"))));
    let (agent, _) = fixture.agent(script, 9, None);
    let result = agent.run("write parts").await.unwrap();
    assert_eq!(result.stop_reason, AgentStopReason::Incomplete);
    assert_eq!(result.turns, 1 + MAX_INCOMPLETE_RESPONSES);
}

#[tokio::test]
async fn recovery_continues_after_three_cutoffs_without_a_fake_operator_message() {
    let fixture = Fixture::new();
    let (agent, provider) = fixture.agent(
        vec![
            Ok(create_part("first")),
            Ok(truncated()),
            Ok(truncated()),
            Ok(truncated()),
            Ok(truncated()),
            Ok(create_part("second")),
            Ok(completion("done")),
        ],
        8,
        None,
    );
    let result = agent.run("create both files").await.unwrap();
    assert_eq!(result.final_text, "done");
    assert!(fixture.0.join("second.ts").is_file());
    let requests = provider.requests.lock().unwrap();
    assert!(
        requests[4]
            .iter()
            .any(|m| m.content.contains("[write-recovery]") && m.content.contains("first.ts"))
    );
    assert_eq!(
        result
            .messages
            .iter()
            .filter(|m| m.source == Some(crate::types::MessageSource::OperatorInput))
            .count(),
        1
    );
}

#[tokio::test]
async fn recovery_reserve_is_shared_and_does_not_override_filters() {
    let fixture = Fixture::new();
    let mut script = vec![Ok(create_part("one"))];
    script.extend((0..3).map(|_| Ok(truncated())));
    script.push(Ok(create_part("two")));
    script.extend((0..4).map(|_| Ok(truncated())));
    let (agent, _) = fixture.agent(script, 14, None);
    let result = agent.run("write parts").await.unwrap();
    assert_eq!(result.stop_reason, AgentStopReason::Incomplete);
    assert_eq!(result.turns, 9);
    let mut filtered = truncated();
    filtered.finish_reason = Some("content_filter".into());
    let (agent, _) = fixture.agent(vec![Ok(create_part("three")), Ok(filtered)], 8, None);
    let result = agent.run("write parts").await.unwrap();
    assert_eq!(result.stop_reason, AgentStopReason::Incomplete);
    assert_eq!(result.turns, 2);
}

#[tokio::test]
async fn recovery_requires_action_after_a_promise_and_credits_a_landed_edit() {
    let fixture = Fixture::new();
    let mut write = completion("");
    write.tool_calls.push(ToolCall {
        id: "deliver".into(),
        name: "create_file".into(),
        arguments: r#"{"path":"module.ts","content":"export const ok = true;"}"#.into(),
    });
    let mut cutoff = truncated();
    cutoff.usage = Some(Usage {
        output_tokens: Some(1120),
        ..Default::default()
    });
    let (agent, provider) = fixture.agent(
        vec![
            Ok(cutoff),
            Ok(completion("直接写完所有剩余模块，编译验证，启动游戏。")),
            Ok(write),
            Ok(truncated()),
            Ok(completion("文件已创建，未运行测试。")),
        ],
        6,
        None,
    );
    let result = agent.run("继续写啊").await.unwrap();
    assert_eq!(result.final_text, "文件已创建，未运行测试。");
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("module.ts")).unwrap(),
        "export const ok = true;"
    );
    let requests = provider.requests.lock().unwrap();
    for request in &requests[1..=2] {
        assert!(
            request
                .iter()
                .any(|m| m.content.contains(stream_recovery::SMALL_STEP)
                    && m.content.contains("1120 output tokens"))
        );
    }
    assert!(
        !requests[3]
            .iter()
            .any(|m| m.content.contains(stream_recovery::SMALL_STEP))
    );
}

#[tokio::test]
async fn repeated_promises_after_cutoff_are_bounded_and_not_success() {
    let fixture = Fixture::new();
    let (agent, _) = fixture.agent(vec![Ok(truncated()),
        Ok(completion("好，我直接一口气把所有剩余模块全部写完，然后编译验证、启动 dev server。不再分步骤了。")),
        Ok(completion("直接写完所有剩余模块，然后编译验证启动。")),
    ], 8, None);
    let result = agent.run("继续写啊").await.unwrap();
    assert_eq!(result.stop_reason, AgentStopReason::Incomplete);
    assert_eq!(result.turns, MAX_INCOMPLETE_RESPONSES);
    for text in [
        "已写完并验证。",
        "我会写完，但需要你先授权。",
        "继续写完吗？",
        "I will build it once access is granted: blocked.",
    ] {
        assert!(!stream_recovery::plan_only(text));
    }
}

#[tokio::test]
async fn length_recovery_skips_a_completed_write_with_a_new_call_id() {
    let fixture = Fixture::new();
    let mut first = completion("");
    first.tool_calls.push(ToolCall {
        id: "first".into(),
        name: "create_file".into(),
        arguments: r#"{"path":"once.txt","content":"saved"}"#.into(),
    });
    let mut replay = first.clone();
    replay.tool_calls[0].id = "repeated".into();
    let mut denied = completion("");
    denied.tool_calls.push(ToolCall {
        id: "denied".into(),
        name: "create_file".into(),
        arguments: "{}".into(),
    });
    let (agent, _) = fixture.agent(
        vec![
            Ok(first),
            Ok(truncated()),
            Ok(denied),
            Ok(replay),
            Ok(completion("done")),
        ],
        5,
        None,
    );
    let result = agent.run("create once.txt").await.unwrap();
    assert_eq!(result.final_text, "done");
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("once.txt")).unwrap(),
        "saved"
    );
    let receipts: Vec<_> = result
        .messages
        .iter()
        .filter(|m| m.role == Role::Tool)
        .collect();
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[0].tool_call_id.as_deref(), Some("first"));
    assert!(receipts[1].content.starts_with("tool error:"));
    assert!(
        result
            .messages
            .iter()
            .any(|m| m.content == stream_recovery::REPLAY_SKIPPED)
    );
}

#[tokio::test]
async fn stream_recovery_preserves_completed_tools_and_never_executes_partial_calls() {
    let fixture = Fixture::new();
    let call = ToolCall {
        id: "completed".into(),
        name: "create_file".into(),
        arguments: r#"{"path":"once.txt","content":"saved"}"#.into(),
    };
    let mut first = completion("");
    first.tool_calls.push(call.clone());
    let mut partial = completion("");
    partial.tool_calls.push(ToolCall {
        id: "incomplete".into(),
        name: "create_file".into(),
        arguments: r#"{"path":"forbidden.txt","content":"must not execute"}"#.into(),
    });
    let error = ProviderError::StreamInterrupted {
        source: Box::new(ProviderError::InvalidResponse(
            r#"provider emitted a stream error: api_error: niuwoai: Post "[address]": EOF (502: you can retry your request)"#.into(),
        )),
        partial: Box::new(partial),
    };
    let mut repeated = completion("");
    repeated.tool_calls.push(call.clone());
    let mut renamed = completion("");
    renamed.tool_calls.push(ToolCall {
        id: "new-id".into(),
        arguments: r#"{ "content": "saved", "path": "once.txt" }"#.into(),
        ..call
    });
    let (agent, provider) = fixture.agent(
        vec![
            Ok(first),
            Err(error),
            Ok(repeated),
            Ok(renamed),
            Ok(completion("finished")),
        ],
        5,
        None,
    );
    let outcome = agent.run("create once.txt and report").await.unwrap();
    assert_eq!(outcome.final_text, "finished");
    assert_eq!(
        std::fs::read_to_string(fixture.0.join("once.txt")).unwrap(),
        "saved"
    );
    assert!(!fixture.0.join("forbidden.txt").exists());
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    // Both refused replays are recorded. The provider projection deduplicates
    // identical host instructions, so each request receives one reminder.
    assert_eq!(
        outcome
            .messages
            .iter()
            .filter(|m| m.content == stream_recovery::REPLAY_SKIPPED)
            .count(),
        2
    );
    assert_eq!(
        requests[4]
            .iter()
            .filter(|m| m.content.contains(stream_recovery::REPLAY_SKIPPED))
            .count(),
        1
    );
    assert!(
        !outcome
            .messages
            .iter()
            .any(|m| m.tool_call_id.as_deref() == Some("new-id"))
    );
    assert!(
        requests[3]
            .iter()
            .any(|message| message.content.contains(stream_recovery::REPLAY_SKIPPED))
    );
    assert_eq!(
        requests[2]
            .iter()
            .filter(|m| m.tool_call_id.as_deref() == Some("completed"))
            .count(),
        1
    );
    assert!(
        !requests[2]
            .iter()
            .any(|m| m.tool_calls.iter().any(|c| c.id == "incomplete"))
    );
    assert_eq!(
        outcome
            .messages
            .iter()
            .filter(|m| m.tool_call_id.as_deref() == Some("completed"))
            .count(),
        1
    );
}

fn discard_replays(history: &[Message], calls: &mut Vec<ToolCall>) -> bool {
    let fixture = Fixture::new();
    let tools = ToolRegistry::new(&fixture.0, ApprovalMode::FullAccess).unwrap();
    stream_recovery::discard_replays(history, calls, &tools)
}

#[test]
fn recovery_skips_only_the_same_answered_question() {
    let question = ToolCall {
        id: "q".into(),
        name: "ask_user".into(),
        arguments: r#"{"question":"Which?","options":["A","B"]}"#.into(),
    };
    let replay = ToolCall {
        arguments: r#"{ "options":["A","B"],"question":"Which?" }"#.into(),
        ..question.clone()
    };
    for (receipt, answered) in [
        ("<user_answer>A</user_answer>", true),
        ("tool error: skipped", false),
    ] {
        let mut history = vec![
            Message::user("choose"),
            Message::assistant("", vec![question.clone()]),
            Message::tool(&question, receipt),
        ];
        let mut calls = vec![
            replay.clone(),
            ToolCall {
                id: "other".into(),
                ..question.clone()
            },
            ToolCall {
                arguments: r#"{"question":"Next?"}"#.into(),
                ..question.clone()
            },
        ];
        assert_eq!(discard_replays(&history, &mut calls), answered);
        assert_eq!(calls.len(), if answered { 2 } else { 3 });
        assert_eq!(calls.last().unwrap().arguments, r#"{"question":"Next?"}"#);
        history.push(Message::user("ask again"));
        assert!(!discard_replays(&history, &mut vec![replay.clone()]));
    }
}

#[test]
fn recovery_retries_a_failed_job_once_but_never_restarts_a_stopped_job() {
    let fixture = Fixture::new();
    let jobs = Arc::new(crate::DetachedJobStore::new(&fixture.0).with_owner("current"));
    let tools = ToolRegistry::new(&fixture.0, ApprovalMode::FullAccess)
        .unwrap()
        .with_detached_jobs(jobs.clone());
    let mut counts = Vec::new();
    for (id, exit, preview, receipt) in [
        (
            "job_stopped",
            137,
            false,
            "Background job started: job_stopped (pid 1).",
        ),
        (
            "job_failed",
            7,
            false,
            "Background job started: job_failed (pid 1).",
        ),
        (
            "job_preview",
            7,
            true,
            "Background job started: job_preview (pid 1).",
        ),
        (
            "job_timeout",
            7,
            false,
            "Command did not complete within its 10-second timeout and was moved to the background (job job_timeout).",
        ),
        (
            "job_stdout",
            7,
            false,
            "exit_code: 0\nBackground job started: job_stdout (pid 1).",
        ),
    ] {
        let dir = jobs.directory().join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let job = crate::DetachedJob {
            id: id.into(),
            command: "serve".into(),
            label: "test".into(),
            workspace: fixture.0.clone(),
            pid: std::process::id(),
            started_marker: None,
            created_at: 0,
            owner: Some("current".into()),
            preview,
        };
        std::fs::write(dir.join("meta.json"), serde_json::to_vec(&job).unwrap()).unwrap();
        std::fs::write(dir.join("exit"), exit.to_string()).unwrap();
        let call = |id: &str| ToolCall {
            name: "run_command".into(),
            id: id.into(),
            arguments:
                serde_json::json!({"command":"serve","preview":preview,"run_in_background":true})
                    .to_string(),
        };
        let history = [
            Message::user("check"),
            Message::assistant("", vec![call("start")]),
            Message::tool(&call("start"), receipt),
        ];
        let mut calls = vec![call("retry"), call("duplicate")];
        super::stream_recovery::discard_replays(&history, &mut calls, &tools);
        counts.push(calls.len());
    }
    assert_eq!(counts, [0, 1, 1, 1, 0]);
}

#[cfg(unix)]
#[tokio::test]
async fn recovery_allows_retry_only_for_failed_owned_background_commands() {
    for (owner, exit, retry) in [
        ("current", "7", true),
        ("current", "0", false),
        ("other", "7", false),
        ("current", "", false),
    ] {
        let fixture = Fixture::new();
        let jobs = Arc::new(crate::DetachedJobStore::new(&fixture.0).with_owner("current"));
        let dir = jobs.directory().join("job_retry");
        std::fs::create_dir_all(&dir).unwrap();
        let job = crate::DetachedJob {
            id: "job_retry".into(),
            command: "printf retried".into(),
            label: "test".into(),
            workspace: fixture.0.clone(),
            pid: std::process::id(),
            started_marker: None,
            created_at: 0,
            owner: Some(owner.into()),
            preview: false,
        };
        std::fs::write(dir.join("meta.json"), serde_json::to_vec(&job).unwrap()).unwrap();
        if !exit.is_empty() {
            std::fs::write(dir.join("exit"), exit).unwrap();
        }
        let initial = ToolCall {
            name: "run_command".into(),
            id: "start".into(),
            arguments: r#"{"command":"printf retried","run_in_background":true}"#.into(),
        };
        let mut proposed = completion("");
        proposed.tool_calls.push(ToolCall {
            id: "retry".into(),
            arguments: r#"{"command":"printf retried"}"#.into(),
            ..initial.clone()
        });
        let (mut agent, _) = fixture.agent(
            vec![Ok(truncated()), Ok(proposed), Ok(completion("done"))],
            3,
            None,
        );
        agent.tools = ToolRegistry::new(&fixture.0, ApprovalMode::FullAccess)
            .unwrap()
            .with_detached_jobs(jobs);
        let result = agent
            .run_with_history(
                vec![
                    Message::user("run check"),
                    Message::assistant("", vec![initial.clone()]),
                    Message::tool(&initial, "Background job started: job_retry (pid 1)."),
                    Message::assistant("exit_code: 7", vec![]),
                    crate::checkpoint::CheckpointMetadata::default()
                        .recovery_notice()
                        .unwrap(),
                ],
                "resume",
            )
            .await
            .unwrap();
        assert_eq!(
            result.messages.iter().any(
                |m| m.tool_call_id.as_deref() == Some("retry") && m.content.contains("retried")
            ),
            retry,
            "{owner} exit={exit}"
        );
    }
}

#[test]
fn recovery_matches_successful_effects_even_when_ids_collide() {
    let command = |id: &str, name: &str| ToolCall {
        id: id.into(),
        name: "run_command".into(),
        arguments: serde_json::json!({"command": name}).to_string(),
    };
    let mut history = vec![Message::user("run checks")];
    for (id, output) in [
        ("done", "exit_code: 0\n"),
        ("failed", "exit_code: 1\n"),
        ("blocked", "tool error: denied"),
        ("unknown", super::uncertain::UNKNOWN_RESULT),
    ] {
        let call = command(id, id);
        history.push(Message::assistant("", vec![call.clone()]));
        history.push(Message::tool(&call, output));
    }
    let mut proposed = vec![
        command("new", "done"),
        command("done", "different"),
        command("retry", "failed"),
        command("blocked", "blocked"),
        command("unknown", "unknown"),
    ];
    assert!(discard_replays(&history, &mut proposed));
    assert_eq!(
        proposed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["done", "retry", "blocked", "unknown"]
    );
    let unknown = super::uncertain::UncertainCalls::recover(&mut history);
    assert!(unknown.needs_approval(&proposed[3]));
    history.push(Message::user("repeat the first check"));
    let mut next = vec![command("done", "done")];
    assert!(!discard_replays(&history, &mut next));
}

#[test]
fn stream_recovery_filters_only_receipted_effects_of_the_active_task() {
    let call = |id: &str, name: &str, args: &str| ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: args.into(),
    };
    let earlier = call("old", "run_command", r#"{"command":"old-task"}"#);
    let sent = call("sent", "mcp__demo__send", r#"{"to":"Ada"}"#);
    let published = call("done", "run_command", r#"{"command":"publish"}"#);
    let denied = call("denied", "run_command", r#"{"command":"denied"}"#);
    let unknown = call("unknown", "run_command", r#"{"command":"uncertain"}"#);
    let read = call("read", "read_file", r#"{"path":"result"}"#);
    let mut history = vec![
        Message::user("earlier task"),
        Message::assistant("", vec![earlier.clone()]),
        Message::tool(&earlier, "exit_code: 0\n"),
        Message::user("current task"),
        Message::assistant(
            "",
            vec![
                sent.clone(),
                published.clone(),
                denied.clone(),
                unknown.clone(),
                read.clone(),
            ],
        ),
        Message::tool(&sent, "received"),
        Message::tool(&published, "exit_code: 0\n"),
        Message::tool(&denied, "tool error: denied"),
        Message::tool(&unknown, super::uncertain::UNKNOWN_RESULT),
        Message::tool(&read, "result"),
        crate::checkpoint::CheckpointMetadata::default()
            .recovery_notice()
            .unwrap(),
    ];
    assert!(stream_recovery::checkpoint_resume(&history));
    history.push(Message::user("resume"));
    let mut proposed = vec![
        call("one", "run_command", r#"{"command":"old-task"}"#),
        call(
            "two",
            "call_mcp_tool",
            r#"{"arguments":{"to":"Ada"},"name":"mcp__demo__send"}"#,
        ),
        call(
            "three",
            "run_command",
            r#"{"label":"retry","command":"publish","timeout_seconds":30}"#,
        ),
        call("four", "run_command", r#"{"command":"denied"}"#),
        call("five", "run_command", r#"{"command":"uncertain"}"#),
        call("six", "read_file", r#"{"path":"result"}"#),
        call(
            "seven",
            "run_command",
            r#"{"command":"publish","cwd":"other"}"#,
        ),
    ];
    assert!(discard_replays(&history, &mut proposed));
    assert_eq!(
        proposed.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["one", "four", "five", "six", "seven"]
    );
    let uncertain = super::uncertain::UncertainCalls::recover(&mut history);
    assert!(uncertain.needs_approval(&proposed[2]));
}

#[tokio::test]
async fn stream_recovery_checks_saved_effects_after_a_restart_and_read() {
    use crate::checkpoint::{CheckpointSink, CheckpointStatus, RunCheckpoint};

    #[derive(Default)]
    struct Saved(Mutex<Option<RunCheckpoint>>);
    impl CheckpointSink for Saved {
        fn save(&self, snapshot: &RunCheckpoint) -> Result<(), String> {
            *self.0.lock().unwrap() = Some(snapshot.clone());
            Ok(())
        }
    }
    let fixture = Fixture::new();
    let saved = Saved::default();
    let mut first = completion("");
    first.tool_calls.push(ToolCall {
        id: "original".into(),
        name: "create_file".into(),
        arguments: r#"{"path":"once.txt","content":"saved"}"#.into(),
    });
    let mut repeated = first.clone();
    repeated.tool_calls[0].id = "reissued".into();
    let (agent, _) = fixture.agent(vec![Ok(first), Err(interrupted())], 2, None);
    let result = agent
        .run_checkpointed(vec![], Message::user("create once.txt"), Some(&saved))
        .await;
    assert!(matches!(
        result,
        Err(AgentError::Provider(
            ProviderError::StreamInterrupted { .. }
        ))
    ));
    let snapshot = saved.0.lock().unwrap().take().unwrap();
    assert_eq!(snapshot.metadata.status, CheckpointStatus::Failed);
    let mut history = snapshot.messages;
    history.push(snapshot.metadata.recovery_notice().unwrap());
    let mut read = completion("");
    read.tool_calls.push(ToolCall {
        id: "check".into(),
        name: "read_file".into(),
        arguments: r#"{"path":"once.txt"}"#.into(),
    });
    let (resumed, _) = fixture.agent(
        vec![Ok(read), Ok(repeated), Ok(completion("finished"))],
        3,
        None,
    );
    let outcome = resumed
        .run_checkpointed(history, Message::user("resume"), Some(&saved))
        .await
        .unwrap();
    assert!(
        outcome
            .messages
            .iter()
            .any(|m| m.tool_call_id.as_deref() == Some("check"))
    );
    assert!(
        !outcome
            .messages
            .iter()
            .any(|m| m.tool_call_id.as_deref() == Some("reissued"))
    );
    assert!(
        outcome
            .messages
            .iter()
            .any(|m| m.content == stream_recovery::REPLAY_SKIPPED)
    );
}

#[tokio::test]
async fn stream_recovery_handles_truncated_http_body_but_not_json_decode_errors() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for extra in [32, 0] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                header.push(socket.read_u8().await.unwrap());
            }
            let body = "data: saved\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len() + extra
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let response = client.get(&url).send().await.unwrap();
    let mut delivered = String::new();
    let error = crate::provider::sse::read_stream(
        response,
        tokio::time::Instant::now() + Duration::from_secs(5),
        |event| {
            delivered.push_str(&event.data);
            std::future::ready(Ok(false))
        },
    )
    .await
    .unwrap_err();
    assert_eq!(delivered, "saved");
    assert!(
        matches!(&error, ProviderError::Request(e) if e.is_decode() || e.is_body()),
        "{error:?}"
    );
    let interrupted = |source| ProviderError::StreamInterrupted {
        source: Box::new(source),
        partial: Box::new(completion(&delivered)),
    };
    let truncated = interrupted(error);
    assert!(stream_recovery::can_recover(&truncated), "{truncated:?}");
    let malformed = client
        .get(url)
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap_err();
    assert!(malformed.is_decode());
    assert!(!stream_recovery::can_recover(&interrupted(
        ProviderError::Request(malformed)
    )));
    server.await.unwrap();

    let fixture = Fixture::new();
    let (agent, provider) =
        fixture.agent(vec![Err(truncated), Ok(completion("continued"))], 2, None);
    let outcome = agent.run("answer").await.unwrap();
    assert_eq!(outcome.final_text, "continued");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        outcome
            .messages
            .iter()
            .filter(|m| m.content == "saved")
            .count(),
        1
    );
}
