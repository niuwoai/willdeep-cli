use std::collections::VecDeque;
use std::sync::Mutex;

use super::*;
use crate::provider::Provider;
use crate::tools::ApprovalMode;
use crate::types::{Completion, MessageAttachment, ToolDefinition};

mod failure_recovery;
mod stale_verification;

struct RecordingProvider {
    replies: Mutex<VecDeque<String>>,
    requests: Mutex<Vec<Vec<Message>>>,
}

struct UsageProvider;

#[tokio::test]
async fn first_response_latency_is_captured_before_stream_completion() {
    struct DelayedStream;
    #[async_trait]
    impl Provider for DelayedStream {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            unreachable!("streaming entry point required")
        }
        async fn complete_with_events(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            events: &dyn crate::provider::ProviderEventSink,
        ) -> Result<Completion, ProviderError> {
            events
                .emit(crate::provider::ProviderEvent::TextDelta("ready".into()))
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            Ok(Completion {
                reasoning: None,
                content: "ready".into(),
                tool_calls: Vec::new(),
                usage: None,
                finish_reason: Some("stop".into()),
            })
        }
    }
    let root =
        std::env::temp_dir().join(format!("willdeep-first-response-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let agent = Agent::new(
        Arc::new(DelayedStream),
        ToolRegistry::new(&root, ApprovalMode::ReadOnly).unwrap(),
        AgentConfig {
            max_turns: 1,
            system_prompt: String::new(),
            context_window: 32000,
            token_budget: None,
        },
    );
    let started = std::time::Instant::now();
    let result = agent.run("say ready").await.unwrap();
    let elapsed = started.elapsed().as_millis() as u64;
    assert!(elapsed.saturating_sub(result.first_response_millis.unwrap()) >= 95);
    assert_eq!(result.final_text, "ready");
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn configured_verification_reaches_the_model_and_blocks_unchecked_completion() {
    struct ClaimsDone;
    #[async_trait]
    impl Provider for ClaimsDone {
        async fn complete(
            &self,
            messages: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            assert!(messages.iter().any(|message| {
                message.content.contains("[required-verification]")
                    && message.content.contains("cargo test --workspace")
            }));
            Ok(Completion {
                reasoning: None,
                content: "done".into(),
                tool_calls: Vec::new(),
                usage: None,
                finish_reason: Some("stop".into()),
            })
        }
    }
    let root = std::env::temp_dir().join(format!(
        "willdeep-explicit-contract-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let tools = ToolRegistry::new(&root, ApprovalMode::ReadOnly)
        .unwrap()
        .with_verification_snapshot(|| Some("unchanged".into()));
    tools
        .require_verifications(&["cargo test --workspace".into()])
        .unwrap();
    let agent = Agent::new(
        Arc::new(ClaimsDone),
        tools,
        AgentConfig {
            max_turns: 4,
            system_prompt: "test".into(),
            context_window: 32_000,
            token_budget: None,
        },
    );
    let outcome = agent.run("finish the task").await.unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Unverified);
    assert_eq!(outcome.turns, 3);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn changed_workspace_cannot_finish_without_current_verification() {
    struct ClaimComplete(std::path::PathBuf);
    #[async_trait]
    impl Provider for ClaimComplete {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            std::fs::write(self.0.join("revision"), "changed").unwrap();
            Ok(Completion {
                reasoning: None,
                content: "<goal-status>complete</goal-status> Everything is complete".into(),
                tool_calls: Vec::new(),
                usage: None,
                finish_reason: Some("stop".into()),
            })
        }
    }
    let root =
        std::env::temp_dir().join(format!("willdeep-completion-gate-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("revision"), "initial").unwrap();
    let captured = root.clone();
    let tools = ToolRegistry::new(&root, ApprovalMode::ReadOnly)
        .unwrap()
        .with_verification_snapshot(move || std::fs::read_to_string(captured.join("revision")).ok())
        .with_verification_reporter(|_| {});
    let continuation = Arc::new(GoalContinuation::new());
    continuation.activate("finish the task", crate::goal::GoalBudget::default());
    let agent = Agent::new(
        Arc::new(ClaimComplete(root.clone())),
        tools,
        AgentConfig {
            max_turns: 5,
            system_prompt: "test".into(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_goal_continuation(continuation);
    let result = agent.run("finish the task").await.unwrap();
    assert_eq!(result.stop_reason, AgentStopReason::Unverified);
    assert_eq!(result.turns, 3);
    assert!(result.messages.iter().any(|message| {
        message.content.contains("completion-verification-required")
            && message
                .content
                .contains("no passing verification for the current snapshot")
    }));
    std::fs::remove_dir_all(root).unwrap();
}

struct ConcurrentReadSink {
    barrier: tokio::sync::Barrier,
    active: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl EventSink for ConcurrentReadSink {
    async fn emit(&self, event: AgentEvent) {
        use std::sync::atomic::Ordering::SeqCst;
        if matches!(event, AgentEvent::ToolRequested(_)) {
            let active = self.active.fetch_add(1, SeqCst) + 1;
            self.peak.fetch_max(active, SeqCst);
            self.barrier.wait().await;
            self.active.fetch_sub(1, SeqCst);
        }
    }
}

#[tokio::test]
async fn independent_reads_overlap_but_mixed_batches_stay_serial() {
    let root = std::env::temp_dir().join(format!("willdeep-parallel-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let mut calls = Vec::new();
    for index in 0..8 {
        let path = format!("{index}.txt");
        std::fs::write(root.join(&path), format!("value-{index}")).unwrap();
        calls.push(ToolCall {
            id: index.to_string(),
            name: "read_file".into(),
            arguments: serde_json::json!({"path":path}).to_string(),
        });
    }
    let sink = Arc::new(ConcurrentReadSink {
        barrier: tokio::sync::Barrier::new(4),
        active: 0.into(),
        peak: 0.into(),
    });
    let agent = Agent::new(
        RecordingProvider::new(&[]),
        ToolRegistry::new(&root, ApprovalMode::Strict).unwrap(),
        AgentConfig {
            max_turns: 2,
            system_prompt: "test".into(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_event_sink(sink.clone());
    let mut rules = crate::project_rules::ProjectRules::new(&root).unwrap();
    let results = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        agent.parallel_reads(&calls, &mut rules),
    )
    .await
    .expect("four independent reads must start without waiting for the first to finish")
    .unwrap();
    for (index, result) in results.into_iter().enumerate() {
        assert!(
            result.unwrap().contains(&format!("value-{index}")),
            "results preserve provider order"
        );
    }
    assert_eq!(sink.peak.load(std::sync::atomic::Ordering::SeqCst), 4);
    calls[1].name = "create_file".into();
    assert!(agent.parallel_reads(&calls, &mut rules).await.is_none());
    calls[1].name = "read_file".into();
    std::fs::write(
        root.join("AGENTS.md"),
        "Do not inspect files until these rules are read.",
    )
    .unwrap();
    let results = agent.parallel_reads(&calls, &mut rules).await.unwrap();
    assert!(
        results
            .iter()
            .all(|result| matches!(result, Err(ToolError::HookDenied(_))))
    );
    let mut agent = agent;
    agent.tools =
        agent
            .tools
            .with_hooks(crate::hooks::HookRegistry::new(vec![crate::hooks::Hook {
                name: "serial audit".into(),
                event: crate::hooks::HookEvent::PreTool,
                command: "exit 99".into(),
                blocking: true,
                timeout: std::time::Duration::from_secs(1),
                on_error: Default::default(),
            }]));
    assert!(
        agent.parallel_reads(&calls, &mut rules).await.is_none(),
        "hooks may have side effects and cannot overlap"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn auxiliary_title_and_compression_fall_back_after_empty_local_reply() {
    let local_title = RecordingProvider::new(&[""]);
    let remote_title = RecordingProvider::new(&["修复登录 bug"]);
    let local_compressor = RecordingProvider::new(&[""]);
    let remote_compressor = RecordingProvider::new(&["preserved summary"]);
    let agent = Agent::new(
        RecordingProvider::new(&[]),
        registry("auxiliary-fallback"),
        AgentConfig {
            max_turns: 2,
            system_prompt: "test".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_titlers(vec![local_title.clone(), remote_title.clone()])
    .with_compressors(vec![
        (local_compressor.clone(), false),
        (remote_compressor.clone(), false),
    ]);
    assert_eq!(
        agent
            .summarize_title("Fix login", "Updated handler")
            .await
            .as_deref(),
        Some("修复登录 bug")
    );
    let history = (0..16)
        .map(|index| {
            if index % 2 == 0 {
                Message::user(format!("constraint {index}"))
            } else {
                Message::assistant(format!("observed {index}"), Vec::new())
            }
        })
        .collect();
    let compressed = agent.compress_history(history).await.unwrap();
    assert!(
        compressed
            .iter()
            .any(|message| message.content.contains("preserved summary"))
    );
    for provider in [
        local_title,
        remote_title,
        local_compressor,
        remote_compressor,
    ] {
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
    }
}

struct TruncatedProvider {
    calls: std::sync::atomic::AtomicUsize,
    forever: bool,
}

#[async_trait]
impl Provider for TruncatedProvider {
    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let incomplete = call == 0 || self.forever;
        if call > 0 {
            assert!(
                messages
                    .iter()
                    .any(|message| message.content.contains("[response-incomplete]"))
            );
        }
        Ok(Completion {
            reasoning: None,
            content: if incomplete {
                "partial"
            } else {
                "actual final answer"
            }
            .to_owned(),
            tool_calls: if incomplete {
                vec![ToolCall {
                    id: format!("partial-{call}"),
                    name: "create_file".to_owned(),
                    arguments: r#"{"path":"must-not-exist.txt","content":"truncated action"}"#
                        .to_owned(),
                }]
            } else {
                Vec::new()
            },
            finish_reason: Some(if incomplete { "length" } else { "stop" }.to_owned()),
            usage: None,
        })
    }
}

#[tokio::test]
async fn truncated_responses_continue_without_executing_partial_tool_calls() {
    let tools = registry("truncated");
    let path = tools.workspace().join("must-not-exist.txt");
    let agent = Agent::new(
        Arc::new(TruncatedProvider {
            calls: 0.into(),
            forever: false,
        }),
        tools,
        AgentConfig {
            max_turns: 4,
            system_prompt: "test".to_owned(),
            context_window: 32_000,
            token_budget: None,
        },
    );
    let result = agent.run("do the task").await.unwrap();
    assert_eq!(result.final_text, "actual final answer");
    assert_eq!(result.turns, 2);
    assert!(!path.exists());
    assert!(
        result
            .messages
            .iter()
            .all(|message| message.tool_calls.is_empty())
    );
}

#[tokio::test]
async fn repeated_truncation_is_partial_instead_of_success_or_an_infinite_loop() {
    let agent = Agent::new(
        Arc::new(TruncatedProvider {
            calls: 0.into(),
            forever: true,
        }),
        registry("truncated-limit"),
        AgentConfig {
            max_turns: 10,
            system_prompt: "test".to_owned(),
            context_window: 32_000,
            token_budget: None,
        },
    );
    let result = agent.run("do the task").await.unwrap();
    assert_eq!(result.stop_reason, AgentStopReason::Incomplete);
    assert_eq!(result.turns, MAX_INCOMPLETE_RESPONSES);
}

struct InterleavedTruncation {
    calls: std::sync::atomic::AtomicUsize,
    inbox: Arc<AgentInstructionInbox>,
    steer_at: Option<usize>,
}

#[async_trait]
impl Provider for InterleavedTruncation {
    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if call == 2 {
            assert!(self.inbox.push("parent reminder".into()));
        }
        if self.steer_at == Some(call) {
            assert!(self.inbox.push_operator("only start the server".into()));
        }
        if self.steer_at.is_some_and(|at| call > at) {
            assert!(
                messages
                    .iter()
                    .any(|m| m.content == "only start the server")
            );
        }
        let read = call == 1 || call == 3;
        Ok(Completion {
            reasoning: None,
            content: "partial".into(),
            tool_calls: if read {
                vec![ToolCall {
                    id: format!("read-{call}"),
                    name: "list_directory".into(),
                    arguments: r#"{"path":"."}"#.into(),
                }]
            } else {
                Vec::new()
            },
            finish_reason: Some(if read { "tool_calls" } else { "length" }.into()),
            usage: None,
        })
    }
}

#[tokio::test]
async fn truncation_survives_reads_but_new_operator_input_gets_a_fresh_budget() {
    for (steer_at, expected) in [(None, 5), (Some(3), 7), (Some(4), 8)] {
        let inbox = Arc::new(AgentInstructionInbox::default());
        let agent = Agent::new(
            Arc::new(InterleavedTruncation {
                calls: 0.into(),
                inbox: inbox.clone(),
                steer_at,
            }),
            registry("interleaved-truncation"),
            AgentConfig {
                max_turns: 10,
                system_prompt: "test".into(),
                context_window: 32_000,
                token_budget: None,
            },
        )
        .with_instruction_inbox(inbox);
        let result = agent.run("edit the page").await.unwrap();
        assert_eq!(result.stop_reason, AgentStopReason::Incomplete);
        assert_eq!(result.turns, expected, "steer_at={steer_at:?}");
    }
}

struct InstructionProvider {
    calls: std::sync::atomic::AtomicUsize,
    inbox: Arc<AgentInstructionInbox>,
}

#[async_trait]
impl Provider for InstructionProvider {
    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if call == 0 {
            assert!(self.inbox.push("also inspect tests".to_owned()));
        } else {
            assert!(messages.iter().any(|message| {
                message.content.contains("also inspect tests")
                    && message.role == crate::types::Role::User
            }));
        }
        Ok(Completion {
            reasoning: None,
            content: if call == 0 {
                "first answer"
            } else {
                "revised answer"
            }
            .to_owned(),
            tool_calls: Vec::new(),
            finish_reason: Some("stop".to_owned()),
            usage: None,
        })
    }
}

#[async_trait]
impl Provider for UsageProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        Ok(Completion {
            reasoning: None,
            content: "would otherwise finish".to_owned(),
            tool_calls: Vec::new(),
            finish_reason: Some("stop".to_owned()),
            usage: Some(crate::types::Usage {
                input_tokens: Some(800),
                output_tokens: Some(300),
                total_tokens: Some(1_100),
                cache_read_tokens: None,
                ..crate::types::Usage::default()
            }),
        })
    }
}

impl RecordingProvider {
    fn new(replies: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.iter().map(|value| (*value).to_owned()).collect()),
            requests: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl Provider for RecordingProvider {
    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        self.requests
            .lock()
            .expect("requests")
            .push(messages.to_vec());
        Ok(Completion {
            reasoning: None,
            content: self
                .replies
                .lock()
                .expect("replies")
                .pop_front()
                .expect("reply"),
            tool_calls: Vec::new(),
            finish_reason: Some("stop".to_owned()),
            usage: None,
        })
    }
}

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<AgentEvent>>,
}

#[async_trait]
impl EventSink for RecordingSink {
    async fn emit(&self, event: AgentEvent) {
        self.events.lock().expect("events").push(event);
    }
}

fn registry(name: &str) -> ToolRegistry {
    let root = std::env::temp_dir().join(format!("willdeep-agent-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("workspace");
    ToolRegistry::new(root, ApprovalMode::Strict).expect("registry")
}

/// 每一轮都只发工具调用、永远不给终稿的模型。
struct EndlessToolProvider {
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl Provider for EndlessToolProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        Ok(Completion {
            reasoning: None,
            content: format!("still working, step {call}"),
            tool_calls: vec![crate::types::ToolCall {
                id: format!("call-{call}"),
                name: "list_directory".to_owned(),
                arguments: r#"{"path":"."}"#.to_owned(),
            }],
            finish_reason: Some("tool_calls".to_owned()),
            usage: None,
        })
    }
}

/// 轮次用尽不再是错误：交出最后一段可见文字，停机原因标 `MaxTurns`，
/// 历史里的工具往返一条不少——改动都在，只是没收敛。
/// 每一轮都去读一个不存在的文件：工具失败 + 轮次耗尽，两种 RSI 信号都该落账。
struct MissingFileProvider;

#[async_trait]
impl Provider for MissingFileProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        Ok(Completion {
            reasoning: None,
            content: String::new(),
            tool_calls: vec![crate::types::ToolCall {
                id: uuid::Uuid::new_v4().to_string(),
                name: "read_file".to_owned(),
                arguments: r#"{"path":"missing.txt"}"#.to_owned(),
            }],
            finish_reason: Some("tool_calls".to_owned()),
            usage: None,
        })
    }
}

/// Worker 的记录者挂在 Agent 上：每次工具失败一行，耗尽轮次且没交出任何
/// 文字时再记一行 `agent_incomplete`，`report_len` 为 0 就是「没有结果」。
#[tokio::test]
async fn tool_failures_and_exhausted_turns_reach_the_feedback_ledger() {
    let dir =
        std::env::temp_dir().join(format!("willdeep-agent-feedback-{}", uuid::Uuid::new_v4()));
    let sink = crate::feedback::FeedbackSink::spawn(&dir);
    let worker_id = uuid::Uuid::new_v4();
    let recorder = crate::feedback::FeedbackRecorder::new(sink.clone(), "tui", false)
        .for_worker(worker_id, "implementer");
    let agent = Agent::new(
        Arc::new(MissingFileProvider),
        registry("feedback"),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_feedback(recorder);

    let outcome = agent.run("read it").await.expect("partial, not an error");
    assert_eq!(outcome.stop_reason, AgentStopReason::MaxTurns);
    assert!(sink.flush(std::time::Duration::from_secs(2)));

    let mut rows = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("feedback dir") {
        let text = std::fs::read_to_string(entry.expect("entry").path()).expect("read");
        rows.extend(
            text.lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("row")),
        );
    }
    let failures: Vec<_> = rows
        .iter()
        .filter(|row| row["signal"] == "tool_failed")
        .collect();
    assert_eq!(failures.len(), 2, "{rows:?}");
    assert!(
        failures
            .iter()
            .all(|row| row["tool"] == "read_file" && row["error_class"] == "io")
    );
    let incomplete: Vec<_> = rows
        .iter()
        .filter(|row| row["signal"] == "agent_incomplete")
        .collect();
    assert_eq!(incomplete.len(), 1, "{rows:?}");
    assert_eq!(incomplete[0]["stop_reason"], "max_turns");
    assert_eq!(incomplete[0]["turns"], 2);
    assert_eq!(incomplete[0]["report_len"], 0);
    assert_eq!(incomplete[0]["agent_id"], worker_id.to_string());
    assert_eq!(incomplete[0]["worker_profile"], "implementer");
    // 每次运行收尾都记一行验证结论；这次一条验证命令都没跑。
    let verified: Vec<_> = rows
        .iter()
        .filter(|row| row["signal"] == "run_verified")
        .collect();
    assert_eq!(verified.len(), 1, "{rows:?}");
    assert_eq!(verified[0]["verification"], "unverified");
    assert_eq!(verified[0]["count"], 0);
    assert_eq!(verified[0]["agent_id"], worker_id.to_string());
    let starts: Vec<_> = rows
        .iter()
        .filter(|row| row["signal"] == "run_started")
        .collect();
    assert_eq!(starts.len(), 1);
    assert!(!starts[0]["run_id"].is_null());
    assert_eq!(starts[0]["run_id"], verified[0]["run_id"]);
    assert!(
        failures
            .iter()
            .all(|row| row["run_id"] == starts[0]["run_id"])
    );
    let raw = serde_json::to_string(&rows).expect("json");
    assert!(
        !raw.contains("missing.txt"),
        "tool arguments must never be recorded"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn exhausting_turns_returns_the_partial_result_instead_of_failing() {
    let agent = Agent::new(
        Arc::new(EndlessToolProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        }),
        registry("max-turns-partial"),
        AgentConfig {
            max_turns: 3,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    );

    let outcome = agent
        .run("keep going")
        .await
        .expect("hitting the turn limit must not be an error");

    assert_eq!(outcome.stop_reason, AgentStopReason::MaxTurns);
    assert_eq!(outcome.turns, 3);
    assert_eq!(outcome.final_text, "still working, step 3");
    let tool_results = outcome
        .messages
        .iter()
        .filter(|message| message.role == crate::types::Role::Tool)
        .count();
    assert_eq!(
        tool_results, 3,
        "every tool round trip stays in the history"
    );
}

/// 每一轮都调工具、同时报用量，用来证明目标预算不能被「一直调工具」绕开。
struct ToolAndUsageProvider {
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl Provider for ToolAndUsageProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        Ok(Completion {
            reasoning: None,
            content: format!("still working, step {call}"),
            tool_calls: vec![crate::types::ToolCall {
                id: format!("call-{call}"),
                name: "list_directory".to_owned(),
                arguments: r#"{"path":"."}"#.to_owned(),
            }],
            finish_reason: Some("tool_calls".to_owned()),
            usage: Some(crate::types::Usage {
                input_tokens: Some(400),
                output_tokens: Some(200),
                total_tokens: Some(600),
                cache_read_tokens: None,
                ..crate::types::Usage::default()
            }),
        })
    }
}

/// 目标的 token 预算在模型还在调工具时也生效：超限那一轮的工具调用不执行，
/// 改走收尾引导，停机原因是预算耗尽而不是轮次上限。
#[tokio::test]
async fn a_goal_token_budget_wraps_up_even_while_the_model_keeps_calling_tools() {
    let continuation = Arc::new(GoalContinuation::with_default_budget(
        crate::goal::GoalBudget {
            max_tokens: Some(1_000),
            ..crate::goal::GoalBudget::default()
        },
    ));
    continuation.activate("ship rc7", continuation.default_budget());
    let agent = Agent::new(
        Arc::new(ToolAndUsageProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
        }),
        registry("goal-tool-budget"),
        AgentConfig {
            max_turns: 12,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_goal_continuation(continuation.clone());

    let outcome = agent.run("keep going").await.expect("run");

    let state = continuation.snapshot().expect("goal state");
    assert_eq!(
        outcome.stop_reason,
        AgentStopReason::BudgetLimited,
        "tokens used {} after {} turns",
        state.tokens_used,
        outcome.turns
    );
    let tool_results = outcome
        .messages
        .iter()
        .filter(|message| message.role == crate::types::Role::Tool)
        .count();
    assert_eq!(
        tool_results, 1,
        "only the round before the budget was spent may execute its tool"
    );
    assert!(
        outcome
            .messages
            .iter()
            .any(|message| message.content.contains("[goal-budget-limited]")),
        "the overrun round must carry the handover steering instead of its tool call"
    );
    let state = continuation.snapshot().expect("finished goal state");
    assert_eq!(state.status, crate::goal::GoalStatus::BudgetLimited);
    assert!(
        state.tokens_used >= 1_000,
        "the spent budget must be what stopped the run, got {}",
        state.tokens_used
    );
}

#[tokio::test]
async fn stops_before_returning_when_token_budget_is_exhausted() {
    let agent = Agent::new(
        Arc::new(UsageProvider),
        registry("token-budget"),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: Some(1_000),
        },
    );

    let error = agent.run("work").await.expect_err("budget must stop run");
    assert!(matches!(
        error,
        AgentError::TokenBudgetExceeded {
            budget: 1_000,
            used: 1_100
        }
    ));
}

#[tokio::test]
async fn unknown_usage_blocks_proposed_tools_before_any_side_effect() {
    struct Unbilled;
    #[async_trait]
    impl Provider for Unbilled {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            Ok(Completion {
                tool_calls: vec![ToolCall {
                    id: "write".into(),
                    name: "write_file".into(),
                    arguments: r#"{"path":"unexpected.txt","content":"side effect"}"#.into(),
                }],
                finish_reason: Some("tool_calls".into()),
                ..Completion::default()
            })
        }
    }
    let root =
        std::env::temp_dir().join(format!("willdeep-unknown-usage-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let agent = Agent::new(
        Arc::new(Unbilled),
        ToolRegistry::new(&root, ApprovalMode::FullAccess).unwrap(),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".into(),
            context_window: 128_000,
            token_budget: Some(1000),
        },
    );
    assert!(matches!(
        agent.run("work").await,
        Err(AgentError::TokenBudgetUsageUnknown)
    ));
    assert!(!root.join("unexpected.txt").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn parent_instruction_prevents_early_finish_and_continues_next_turn() {
    let inbox = Arc::new(AgentInstructionInbox::default());
    let provider = Arc::new(InstructionProvider {
        calls: std::sync::atomic::AtomicUsize::new(0),
        inbox: inbox.clone(),
    });
    let agent = Agent::new(
        provider.clone(),
        registry("instructions"),
        AgentConfig {
            max_turns: 3,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_instruction_inbox(inbox);

    let outcome = agent.run("inspect source").await.expect("continued run");
    assert_eq!(outcome.final_text, "revised answer");
    assert_eq!(outcome.turns, 2);
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn checking_pending_instructions_does_not_consume_or_reorder_them() {
    let inbox = AgentInstructionInbox::default();
    assert!(!inbox.has_pending());
    assert!(inbox.push_operator("first".into()));
    assert!(inbox.push("second".into()));
    assert!(inbox.has_pending());
    assert!(inbox.has_pending());
    assert_eq!(
        inbox.drain(),
        vec![
            AgentInstruction::Operator("first".into()),
            AgentInstruction::Parent("second".into())
        ]
    );
    assert!(!inbox.has_pending());
}

struct OperatorSteerProvider {
    calls: std::sync::atomic::AtomicUsize,
    /// 根 Agent 自带的收件箱，Agent 建好之后才拿得到，所以放在槽位里。
    inbox: std::sync::Mutex<Option<Arc<AgentInstructionInbox>>>,
}

#[async_trait]
impl Provider for OperatorSteerProvider {
    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if call == 0 {
            let inbox = self
                .inbox
                .lock()
                .unwrap()
                .clone()
                .expect("inbox slot filled");
            assert!(inbox.push_operator("先别删，只改 handler".to_owned()));
        } else {
            // 用户插话以用户身份进对话，不裹「parent Agent」那层宿主口吻。
            let steer = messages
                .iter()
                .find(|message| message.content == "先别删，只改 handler")
                .expect("operator steering reaches the next model call");
            assert_eq!(steer.role, crate::types::Role::User);
            assert_eq!(
                steer.source,
                Some(crate::types::MessageSource::OperatorInput)
            );
            assert!(
                !messages
                    .iter()
                    .any(|message| message.content.contains("Additional instructions")),
                "no parent-agent wrapper for operator steering"
            );
        }
        Ok(Completion {
            reasoning: None,
            content: if call == 0 {
                "first answer"
            } else {
                "revised answer"
            }
            .to_owned(),
            tool_calls: Vec::new(),
            finish_reason: Some("stop".to_owned()),
            usage: None,
        })
    }
}

/// 根 Agent 自带收件箱：用户在本轮进行中说的话在下一次调模型前以用户身份注入，
/// 模型刚要收尾也会因此再跑一轮。
#[tokio::test]
async fn operator_steering_is_injected_as_a_user_message_before_the_next_call() {
    let provider = Arc::new(OperatorSteerProvider {
        calls: std::sync::atomic::AtomicUsize::new(0),
        inbox: std::sync::Mutex::new(None),
    });
    let agent = Agent::new(
        provider.clone(),
        registry("steering"),
        AgentConfig {
            max_turns: 3,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    );
    let inbox = agent
        .instruction_inbox()
        .expect("root agents carry an inbox");
    *provider.inbox.lock().unwrap() = Some(inbox);

    let outcome = agent
        .run("delete the upload module")
        .await
        .expect("continued run");
    assert_eq!(outcome.final_text, "revised answer");
    assert_eq!(outcome.turns, 2);
    assert!(outcome.messages.iter().any(|message| {
        message.content == "先别删，只改 handler"
            && message.source == Some(crate::types::MessageSource::OperatorInput)
    }));
}

struct QueuedOperatorInput {
    id: uuid::Uuid,
    text: &'static str,
    saves: Arc<std::sync::atomic::AtomicUsize>,
    saves_when_delivery_returns: Mutex<Option<usize>>,
}

impl OperatorQueue for QueuedOperatorInput {
    fn deliver(&self, commit: &mut QueuedInputCommit<'_>) -> Result<(), AgentError> {
        commit(self.id, self.text)?;
        *self.saves_when_delivery_returns.lock().expect("ack") =
            Some(self.saves.load(std::sync::atomic::Ordering::SeqCst));
        Ok(())
    }
}

/// The Runtime may only drop a durable queue row after the message is in the
/// conversation checkpoint, so a crash between the two replays instead of losing it.
#[test]
fn queued_operator_input_is_saved_before_the_runtime_acknowledges_it() {
    let id = uuid::Uuid::new_v4();
    let saves = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let queue = Arc::new(QueuedOperatorInput {
        id,
        text: "keep the handler",
        saves: saves.clone(),
        saves_when_delivery_returns: Mutex::new(None),
    });
    let agent = Agent::new(
        RecordingProvider::new(&[]),
        registry("queued-operator-input"),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    );
    agent
        .instruction_inbox()
        .expect("root agents carry an inbox")
        .with_operator_queue(queue.clone())
        .expect("queue is bound once");
    assert!(agent.instruction_inbox().unwrap().has_operator_queue());
    let mut messages = vec![Message::user("original")];
    let appended = agent
        .append_queued_operator_input(&mut messages, &mut |candidate| {
            saves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(
                candidate.last().map(|message| message.content.as_str()),
                Some("keep the handler")
            );
            Ok(())
        })
        .expect("queued input commits");
    assert!(appended);
    assert_eq!(*queue.saves_when_delivery_returns.lock().unwrap(), Some(1));
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].role, crate::types::Role::User);
    assert_eq!(messages[1].content, "keep the handler");
    assert_eq!(messages[1].runtime_turn_id, Some(id));

    // A failed checkpoint write fails the delivery, so the Runtime keeps the row
    // and reports it as uncertain instead of pretending the user was heard.
    let mut unsaved = vec![Message::user("original")];
    let rejected = agent.append_queued_operator_input(&mut unsaved, &mut |_| {
        Err(AgentError::Checkpoint("disk full".to_owned()))
    });
    assert!(rejected.is_err());
    assert_eq!(unsaved.len(), 1);
}

fn kernel_event(
    interrupt: crate::kernel::InterruptPolicy,
    title: &str,
) -> willdeep_runtime_protocol::KernelEvent {
    crate::kernel::host_event(
        uuid::Uuid::nil(),
        willdeep_runtime_protocol::EventSource::Worker,
        "worker.completed",
        willdeep_runtime_protocol::EventPriority::Normal,
        interrupt,
        title,
        None,
        Some(title.to_owned()),
        false,
    )
}

fn kernel_agent(provider: Arc<dyn Provider>, kernel: crate::kernel::EventKernel) -> Agent {
    Agent::new(
        provider,
        registry("kernel"),
        AgentConfig {
            max_turns: 4,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_event_kernel(kernel)
}

#[tokio::test]
async fn parent_request_distinguishes_routine_git_from_planned_work() {
    let provider = RecordingProvider::new(&["done"]);
    let agent = kernel_agent(provider.clone(), crate::kernel::EventKernel::new());
    agent.run("这些都提交一下吧").await.expect("run");

    let requests = provider.requests.lock().expect("requests");
    let prompt = &requests[0][0].content;
    assert_eq!(requests[0][0].role, crate::types::Role::System);
    assert!(prompt.contains("Execute bounded, routine requests directly"));
    assert!(prompt.contains("A local Git commit of known changes"));
    assert!(prompt.contains("Create a plan when the user asks for one"));
    assert!(prompt.contains("Keep active /goal criteria and already-running planned work current"));
    assert!(!prompt.contains("For multi-step work use update_plan"));
}

/// `await_agents` 已经把报告交给了模型的 Worker：它的完成通知在 turn 边界
/// 被直接结账为已处理，不再作为材料注入第二遍。
#[tokio::test]
async fn awaited_worker_notices_are_not_injected_again() {
    let registry = Arc::new(crate::BackgroundTaskRegistry::default());
    let mut finished = registry.subscribe();
    let id = registry.start_retriable(
        crate::background::BackgroundTaskKind::Subagent,
        "scout".to_owned(),
        || async {
            crate::background::TaskResult {
                status: crate::BackgroundTaskStatus::Completed,
                exit_code: Some(0),
                output: "UNIQUE-REPORT-TEXT".to_owned(),
            }
        },
    );
    let event = finished.recv().await.expect("finished");
    let kernel = crate::kernel::EventKernel::new();
    kernel.publish(
        crate::kernel::background_task_event(uuid::Uuid::nil(), &event.snapshot, event.notice),
        crate::kernel::DedupPolicy::Once,
    );
    registry.mark_delivered(&id);
    let provider = RecordingProvider::new(&["done"]);
    let agent = kernel_agent(provider.clone(), kernel.clone()).with_background_tasks(registry);

    agent.run("carry on").await.expect("run");
    let requests = provider.requests.lock().expect("requests");
    assert!(
        !requests[0]
            .iter()
            .any(|message| message.content.contains("UNIQUE-REPORT-TEXT")),
        "an awaited report must not be delivered twice"
    );
    assert!(
        kernel.take_for_model(4).is_empty(),
        "the notice is settled, not left pending"
    );
}

/// 待投递事件在 turn 边界进入对话，作为用户消息而不是系统提示词。
#[tokio::test]
async fn kernel_events_reach_the_model_as_user_material() {
    let kernel = crate::kernel::EventKernel::new();
    kernel.publish(
        kernel_event(
            crate::kernel::InterruptPolicy::YieldAtBoundary,
            "tests green",
        ),
        crate::kernel::DedupPolicy::Once,
    );
    let provider = RecordingProvider::new(&["done"]);
    let agent = kernel_agent(provider.clone(), kernel.clone());

    let outcome = agent.run("carry on").await.expect("run");
    assert_eq!(outcome.final_text, "done");

    let requests = provider.requests.lock().expect("requests");
    let delivered = requests[0]
        .iter()
        .find(|message| message.content.contains("tests green"))
        .expect("event text must reach the model");
    assert_eq!(
        delivered.role,
        crate::types::Role::User,
        "事件是材料不是系统指令"
    );
    // 请求成功之后才算处理完。
    assert!(kernel.take_for_model(4).is_empty());
    assert_eq!(
        kernel.snapshot()[0].delivery.state,
        willdeep_runtime_protocol::DeliveryState::Handled
    );
}

struct FailingProvider;

#[async_trait]
impl Provider for FailingProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        Err(ProviderError::InvalidResponse(
            "upstream is down".to_owned(),
        ))
    }
}

/// 请求失败时这一轮的 messages 全丢，所以事件必须回到待投递。
///
/// 这是 lease 的全部意义：提前 ack 的话，这条事件就在一次谁也没看见的
/// 请求里永久消失了。
#[tokio::test]
async fn a_failed_request_puts_its_events_back() {
    let kernel = crate::kernel::EventKernel::new();
    kernel.publish(
        kernel_event(
            crate::kernel::InterruptPolicy::YieldAtBoundary,
            "build broke",
        ),
        crate::kernel::DedupPolicy::Once,
    );
    let agent = kernel_agent(Arc::new(FailingProvider), kernel.clone());
    agent.run("carry on").await.expect_err("provider is down");

    assert_eq!(
        kernel.snapshot()[0].delivery.state,
        willdeep_runtime_protocol::DeliveryState::Pending
    );
    assert_eq!(kernel.take_for_model(4).len(), 1);
}

/// 宿主签发的抢占取消正在进行的请求，但转录留着，下一轮继续。
struct SlowThenFastProvider {
    kernel: crate::kernel::EventKernel,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl Provider for SlowThenFastProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if call == 0 {
            // 请求进行到一半，一条宿主 critical 事件到达。
            self.kernel.publish(
                kernel_event(crate::kernel::InterruptPolicy::Preempt, "context exhausted"),
                crate::kernel::DedupPolicy::Once,
            );
            // 抢占赢下 select 之前这次请求不该返回。
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            panic!("preemption must cancel this request");
        }
        Ok(Completion {
            reasoning: None,
            content: "picked up after the interrupt".to_owned(),
            tool_calls: Vec::new(),
            finish_reason: Some("stop".to_owned()),
            usage: None,
        })
    }
}

#[tokio::test]
async fn host_preemption_cancels_the_request_and_keeps_the_transcript() {
    let kernel = crate::kernel::EventKernel::new();
    let provider = Arc::new(SlowThenFastProvider {
        kernel: kernel.clone(),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let sink = Arc::new(RecordingSink::default());
    let agent = kernel_agent(provider.clone(), kernel.clone()).with_event_sink(sink.clone());

    let outcome = agent.run("long job").await.expect("run continues");
    assert_eq!(outcome.final_text, "picked up after the interrupt");
    // 第一轮被取消，第二轮才出结果——转录没被回滚，只是那一步作废。
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    let events = sink.events.lock().expect("events");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AgentEvent::TurnPreempted { .. })),
        "抢占要让用户看见，否则界面上就是无故停顿"
    );
}

fn goal_agent(provider: Arc<RecordingProvider>, budget: crate::goal::GoalBudget) -> Agent {
    let continuation = Arc::new(GoalContinuation::new());
    continuation.activate("ship rc7", budget);
    Agent::new(
        provider,
        registry("goal"),
        AgentConfig {
            max_turns: 12,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_goal_continuation(continuation)
}

#[tokio::test]
async fn snapshot_failure_stops_before_provider_but_unsupported_workspaces_can_answer() {
    let provider = RecordingProvider::new(&["answer"]);
    let config = AgentConfig {
        max_turns: 2,
        system_prompt: "system".into(),
        context_window: 128_000,
        token_budget: None,
    };
    let agent = Agent::new(
        provider.clone(),
        registry("snapshot-error")
            .with_fallible_verification_snapshot(|| Err("unreadable repository".into())),
        config.clone(),
    );
    assert!(matches!(
        agent.run("inspect").await,
        Err(AgentError::VerificationSnapshot(_))
    ));
    assert!(provider.requests.lock().unwrap().is_empty());
    let agent = Agent::new(
        provider.clone(),
        registry("snapshot-unsupported").with_fallible_verification_snapshot(|| Ok(None)),
        config,
    );
    let outcome = agent.run("answer a question").await.unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn explicit_external_target_cannot_fall_back_to_a_model_without_a_catalog() {
    let provider = RecordingProvider::new(&["done"]);
    let root = std::env::temp_dir().join(format!(
        "willdeep-explicit-external-route-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).expect("workspace");
    let agent = Agent::new(
        provider.clone(),
        ToolRegistry::new(&root, ApprovalMode::ReadOnly).unwrap(),
        AgentConfig {
            max_turns: 1,
            system_prompt: "system".into(),
            context_window: 32_000,
            token_budget: None,
        },
    );
    for prompt in [
        "@agy inspect the requested files",
        "请用agy 看一下仓库里最近的3次git提次",
    ] {
        assert!(matches!(
            agent.run(prompt).await,
            Err(AgentError::SubagentBlocked(_))
        ));
    }
    assert!(provider.requests.lock().expect("requests").is_empty());
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn autonomous_external_dispatch_gate_accepts_bounded_reads_only() {
    let root = std::env::temp_dir().join(format!(
        "willdeep-auto-dispatch-gate-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(root.join("crates/willdeep-core/src/subagent")).unwrap();
    for path in [
        "Cargo.toml",
        "README.md",
        "crates/willdeep-core/src/subagent/external_policy.rs",
    ] {
        let file = root.join(path);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(file, "fixture").unwrap();
    }

    let prompt = "请检查当前工作区的 Cargo.toml、README.md 和 crates/willdeep-core/src/subagent/external_policy.rs，并回答三个问题。这个任务只读，不要编辑文件，不要运行写入命令。";
    let files = external_read_files(&root, prompt);
    assert_eq!(
        files,
        vec![
            "Cargo.toml",
            "README.md",
            "crates/willdeep-core/src/subagent/external_policy.rs"
        ]
    );
    std::fs::write(root.join("中文 file.rs"), "selected").unwrap();
    std::fs::write(root.join("file.rs"), "unrelated").unwrap();
    assert_eq!(
        external_read_files(
            &root,
            r#"@external:agy 检查 @file:"中文 file.rs" 和 README.md"#
        ),
        ["中文 file.rs", "README.md"]
    );
    assert!(!has_write_intent(prompt));
    assert!(!has_command_intent(prompt));
    assert!(has_write_intent("检查 README.md，然后修改 README.md"));
    assert!(has_command_intent("运行命令 cargo test --workspace"));
    assert!(!has_command_intent("只读检查，不要运行命令"));

    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn without_a_goal_a_plain_reply_still_finishes_immediately() {
    let provider = RecordingProvider::new(&["done", "should never be requested"]);
    let agent = Agent::new(
        provider.clone(),
        registry("no-goal"),
        AgentConfig {
            max_turns: 4,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    );

    let outcome = agent.run("do the thing").await.expect("run");

    assert_eq!(outcome.final_text, "done");
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
    assert_eq!(provider.requests.lock().expect("requests").len(), 1);
}

#[tokio::test]
async fn goal_envelope_activates_continuation_in_the_core_runtime() {
    let provider = RecordingProvider::new(&[
        "I have only inspected the first part.",
        "<goal-status>complete</goal-status> Everything is verified.",
        "<goal-status>complete</goal-status> Everything is verified.",
        "<goal-status>complete</goal-status> Everything is verified.",
    ]);
    let continuation = Arc::new(GoalContinuation::new());
    let agent = Agent::new(
        provider.clone(),
        registry("goal-envelope"),
        AgentConfig {
            max_turns: 4,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_goal_continuation(continuation.clone());

    let outcome = agent
        .run("<goal>\nship the runtime\n</goal>\nContinue until this goal is genuinely complete.\n\ninspect the queue")
        .await
        .expect("an empty checklist cannot close the goal");

    assert_eq!(outcome.turns, 4);
    assert_eq!(outcome.stop_reason, AgentStopReason::MaxTurns);
    assert!(continuation.is_active());
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(requests.len(), 4);
    assert!(
        requests[2]
            .iter()
            .any(|message| message.content.contains("[goal-completion-rejected]")),
        "declaring completion without criteria must be rejected"
    );
}

#[tokio::test]
async fn model_spawn_defaults_to_background_and_returns_before_worker_finishes() {
    struct GatedWorker {
        entered: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
    }

    #[async_trait]
    impl Provider for GatedWorker {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            self.entered.notify_one();
            self.release.acquire().await.unwrap().forget();
            Ok(Completion {
                content: "verified fixture worker result".to_owned(),
                finish_reason: Some("stop".to_owned()),
                ..Completion::default()
            })
        }
    }

    let root =
        std::env::temp_dir().join(format!("willdeep-default-spawn-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let provider = Arc::new(GatedWorker {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Semaphore::new(0),
    });
    let background = Arc::new(BackgroundTaskRegistry::default());
    let mut completion = background.subscribe();
    let sink = Arc::new(RecordingSink::default());
    let catalog = SubagentCatalog::new(
        &root,
        crate::subagent::builtin_profiles(provider.clone()),
        background.clone(),
    )
    .with_event_sink(sink.clone());
    let agent = Agent::new(
        provider.clone(),
        ToolRegistry::new(&root, ApprovalMode::Strict).unwrap(),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_subagents(Arc::new(catalog));
    let call = ToolCall {
        id: "default-worker".to_owned(),
        name: "spawn_agent".to_owned(),
        arguments: serde_json::json!({"profile":"scout","prompt":"Inspect the fixture"})
            .to_string(),
    };
    let timeout = std::time::Duration::from_secs(5);
    let receipt = tokio::time::timeout(timeout, agent.execute_tool(&call))
        .await
        .expect("the spawn call must return before the worker is released")
        .unwrap();
    assert!(receipt.contains("background_task="), "{receipt}");
    tokio::time::timeout(timeout, provider.entered.notified())
        .await
        .expect("worker started in the background");
    {
        let events = sink.events.lock().unwrap();
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::SubagentStarted {
                background: true,
                ..
            }
        )));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AgentEvent::SubagentTurnStarted { turn: 1, .. }))
        );
    }
    assert!(background.has_pending_tasks());
    assert!(background.drain_pending().is_empty());
    provider.release.add_permits(1);
    tokio::time::timeout(timeout, completion.recv())
        .await
        .unwrap()
        .unwrap();
    let reports = background.drain_pending();
    assert_eq!(reports.len(), 1);
    assert!(reports[0].notice.contains("verified fixture worker result"));
    assert!(background.drain_pending().is_empty());

    provider.release.add_permits(1);
    let blocking = ToolCall {
        id: "explicit-foreground".to_owned(),
        arguments: serde_json::json!({"profile":"scout","prompt":"Inspect again","run_in_background":false}).to_string(),
        ..call
    };
    let report = tokio::time::timeout(timeout, agent.execute_tool(&blocking))
        .await
        .unwrap()
        .unwrap();
    assert!(report.contains("verified fixture worker result"));
    assert!(!report.contains("background_task="));
    assert!(background.drain_pending().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn deep_spawn_is_refused_before_provider_work_without_a_ticket() {
    let provider = RecordingProvider::new(&["unused"]);
    let root = std::env::temp_dir().join(format!("willdeep-deep-gate-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("workspace");
    let catalog = Arc::new(SubagentCatalog::new(
        &root,
        crate::subagent::builtin_profiles(provider.clone()),
        Arc::new(BackgroundTaskRegistry::default()),
    ));
    let agent = Agent::new(
        provider,
        registry("deep-gate"),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_subagents(catalog)
    .with_routing_guard(Arc::new(RoutingGuard::new(Default::default())));
    let call = ToolCall {
        id: "deep-1".to_owned(),
        name: "spawn_agent".to_owned(),
        arguments: serde_json::json!({
            "profile": "deep",
            "prompt": "inspect everything"
        })
        .to_string(),
    };

    let error = agent
        .execute_tool(&call)
        .await
        .expect_err("deep without a ticket must be rejected");

    assert!(error.to_string().contains("deep requires escalation"));
    std::fs::remove_dir_all(root).expect("cleanup");
}

/// `small_model_routing = false` 时宿主不挂路由守卫。以前准入挂在路由守卫
/// 上，于是路由一关，专家档就不要票据了。
#[tokio::test]
async fn expert_tier_needs_a_ticket_even_with_small_model_routing_off() {
    let provider = RecordingProvider::new(&["unused"]);
    let root = std::env::temp_dir().join(format!(
        "willdeep-expert-gate-no-routing-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).expect("workspace");
    let catalog = Arc::new(SubagentCatalog::new(
        &root,
        crate::subagent::builtin_profiles(provider.clone()),
        Arc::new(BackgroundTaskRegistry::default()),
    ));
    let agent = Agent::new(
        provider.clone(),
        registry("expert-gate-no-routing"),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_subagents(catalog);
    for (id, arguments) in [
        (
            "tier",
            serde_json::json!({"profile": "generalist", "worker_tier": "expert", "prompt": "inspect everything"}),
        ),
        (
            "legacy-name",
            serde_json::json!({"profile": "deep", "prompt": "inspect everything"}),
        ),
    ] {
        let call = ToolCall {
            id: id.to_owned(),
            name: "spawn_agent".to_owned(),
            arguments: arguments.to_string(),
        };
        let error = agent
            .execute_tool(&call)
            .await
            .expect_err("expert without a ticket must be rejected with routing off");
        assert!(
            error.to_string().contains("deep requires escalation"),
            "{id}: {error}"
        );
    }
    assert!(
        provider.requests.lock().expect("requests").is_empty(),
        "被拒的派工不该碰到模型"
    );

    // 配置的次数上限同样生效：0 次就是一次都不放。
    let guarded = Agent::new(
        provider,
        registry("expert-gate-budget"),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_admission_guard(Arc::new(RoutingGuard::new(crate::RoutingPolicy {
        auto_dispatch_read_only: true,
        max_deep_calls: 0,
    })));
    guarded.admission.record_profile_attempt("generalist");
    let ticket = crate::EscalationTicket {
        reason: "cross-module invariants still conflict".to_owned(),
        attempted_profiles: vec!["generalist".to_owned()],
        context_evidence: "twenty modules remain coupled after slicing".to_owned(),
        why_not_decompose: "the same invariant must be proven across every module".to_owned(),
    };
    let refused = guarded
        .admission
        .authorize_deep(Some(&ticket))
        .expect_err("zero budget refuses");
    assert!(refused.contains("budget exhausted"), "{refused}");
    assert!(guarded.routing.is_none(), "只挂准入，不开路由");
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[tokio::test]
async fn rejected_write_packet_does_not_unlock_deep() {
    let provider = RecordingProvider::new(&["unused"]);
    let root = std::env::temp_dir().join(format!(
        "willdeep-invalid-packet-deep-gate-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).expect("workspace");
    let catalog = Arc::new(SubagentCatalog::new(
        &root,
        crate::subagent::builtin_profiles(provider.clone()),
        Arc::new(BackgroundTaskRegistry::default()),
    ));
    let agent = Agent::new(
        provider,
        registry("invalid-packet-deep-gate"),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_subagents(catalog)
    .with_routing_guard(Arc::new(RoutingGuard::new(Default::default())));
    let invalid_implementer = ToolCall {
        id: "implementer-invalid".to_owned(),
        name: "spawn_agent".to_owned(),
        arguments: serde_json::json!({
            "profile": "implementer",
            "prompt": "change the implementation"
        })
        .to_string(),
    };
    let deep = ToolCall {
        id: "deep-after-invalid".to_owned(),
        name: "spawn_agent".to_owned(),
        arguments: serde_json::json!({
            "profile": "deep",
            "prompt": "inspect everything",
            "escalation": {
                "reason": "cross-module invariants still conflict",
                "attempted_profiles": ["implementer"],
                "context_evidence": "twenty modules remain coupled after slicing",
                "why_not_decompose": "the same invariant must be proven across every module"
            }
        })
        .to_string(),
    };

    let packet_error = agent
        .execute_tool(&invalid_implementer)
        .await
        .expect_err("writing profile without targets must be rejected");
    assert!(packet_error.to_string().contains("files declared up front"));
    let deep_error = agent
        .execute_tool(&deep)
        .await
        .expect_err("rejected task packet must not count as lower-tier evidence");
    assert!(
        deep_error
            .to_string()
            .contains("runtime observed neither a lower-tier worker attempt")
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[test]
fn repeated_goal_text_does_not_poison_the_current_route() {
    let message = "<goal>\nimplement the entire product\n</goal>\nContinue until this goal is genuinely complete.\n\n定位登录检查在哪个文件";
    assert_eq!(
        routing_request_from_message(message),
        "定位登录检查在哪个文件"
    );
}

#[tokio::test]
async fn active_goal_refuses_implicit_stop_until_the_marker_appears() {
    let provider = RecordingProvider::new(&[
        "I finished the first part.",
        "Here is a summary of what I did.",
        "<goal-status>complete</goal-status> rc7 shipped and verified.",
    ]);
    let mut agent = goal_agent(provider.clone(), crate::goal::GoalBudget::default());
    agent.config.max_turns = 3;

    let outcome = agent.run("ship it").await.expect("run");

    assert_eq!(outcome.stop_reason, AgentStopReason::MaxTurns);
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(
        requests.len(),
        3,
        "a completion marker without criteria is refused, not accepted"
    );
    assert!(
        outcome
            .messages
            .iter()
            .any(|message| message.content.contains("[goal-completion-rejected]")),
        "declaring completion without criteria must be rejected"
    );
    assert!(
        requests[1]
            .iter()
            .any(|message| message.content.contains("[goal-continuation]")),
        "the second request must carry the injected steering"
    );
}

/// 连续三轮无进展后落到对账档：写文件不执行，磁盘上的文件一个字节不变。
/// 停在对账档而不是退避档，所以这一轮没有真实的等待。
#[tokio::test]
async fn a_reconcile_round_refuses_a_write_without_touching_the_file() {
    struct WriteAfterStalling {
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait]
    impl Provider for WriteAfterStalling {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            // 前三轮一句空话，第四轮（对账档）才动手写。
            let tool_calls = if call <= 3 {
                Vec::new()
            } else {
                vec![ToolCall {
                    id: format!("call-{call}"),
                    name: "edit_file".to_owned(),
                    arguments:
                        r#"{"path":"notes.txt","old_string":"original","new_string":"rewritten"}"#
                            .to_owned(),
                }]
            };
            Ok(Completion {
                content: format!("round {call}"),
                tool_calls,
                finish_reason: Some("stop".to_owned()),
                ..Completion::default()
            })
        }
    }

    let root = std::env::temp_dir().join(format!("willdeep-reconcile-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).expect("workspace");
    let notes = root.join("notes.txt");
    std::fs::write(&notes, "original").expect("seed file");

    let continuation = Arc::new(GoalContinuation::new());
    continuation.activate("ship rc7", crate::goal::GoalBudget::default());
    let agent = Agent::new(
        Arc::new(WriteAfterStalling {
            calls: std::sync::atomic::AtomicUsize::new(0),
        }),
        ToolRegistry::new(&root, ApprovalMode::FullAccess).expect("registry"),
        AgentConfig {
            max_turns: 4,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_goal_continuation(continuation);

    let outcome = agent.run("ship it").await.expect("run");

    assert_eq!(
        std::fs::read_to_string(&notes).expect("notes"),
        "original",
        "a reconcile round must not write"
    );
    let refusal = outcome
        .messages
        .iter()
        .find(|message| message.role == crate::types::Role::Tool)
        .expect("the refused call is still recorded");
    assert!(
        refusal.content.contains("was not executed"),
        "the model must be told the write did not happen, got: {}",
        refusal.content
    );
    assert!(
        outcome
            .messages
            .iter()
            .any(|message| message.content.contains("[goal-continuation]")),
        "the stalled rounds must still inject steering"
    );
    std::fs::remove_dir_all(root).expect("cleanup");
}

#[tokio::test]
async fn exhausted_budget_wraps_up_instead_of_looping_forever() {
    let provider = RecordingProvider::new(&[
        "still working",
        "another round without finishing",
        "STATE: branch feat/x · REMAINING: finish tests · BLOCKERS: none",
        "should never be requested",
    ]);
    let agent = goal_agent(
        provider.clone(),
        crate::goal::GoalBudget {
            wall_clock: None,
            max_continuations: 1,
            max_tokens: None,
        },
    );

    let outcome = agent.run("ship it").await.expect("run");

    // 一次续推 → 预算耗尽转收尾 → 收尾快照单独占一轮，然后才停。
    assert_eq!(outcome.stop_reason, AgentStopReason::BudgetLimited);
    assert!(outcome.final_text.contains("REMAINING"));
    let requests = provider.requests.lock().expect("requests");
    assert_eq!(requests.len(), 3, "budget must not silently loop forever");
    assert!(
        requests[1]
            .iter()
            .any(|message| message.content.contains("[goal-continuation]")),
        "the first refusal is a normal continuation"
    );
    assert!(
        requests[2]
            .iter()
            .any(|message| message.content.contains("[goal-budget-limited]")),
        "the wrap-up turn must carry the handover steering"
    );
}

/// 每次都报 600 token、从不收尾的模型。
struct TokenHungryProvider {
    requests: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl Provider for TokenHungryProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        self.requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Completion {
            content: "still working on it".to_owned(),
            finish_reason: Some("stop".to_owned()),
            usage: Some(crate::types::Usage {
                input_tokens: Some(500),
                output_tokens: Some(100),
                total_tokens: Some(600),
                cache_read_tokens: None,
                ..crate::types::Usage::default()
            }),
            ..Completion::default()
        })
    }
}

/// RA3：目标的 token 预算按模型报告的用量累计，用尽后有序收尾。
#[tokio::test]
async fn a_goal_wraps_up_when_its_token_budget_is_spent() {
    let provider = Arc::new(TokenHungryProvider { requests: 0.into() });
    let continuation = Arc::new(GoalContinuation::with_default_budget(
        crate::goal::GoalBudget {
            max_tokens: Some(1_000),
            ..crate::goal::GoalBudget::default()
        },
    ));
    continuation.activate("ship rc7", continuation.default_budget());
    let agent = Agent::new(
        provider.clone(),
        registry("goal-tokens"),
        AgentConfig {
            max_turns: 12,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_goal_continuation(continuation.clone());

    let outcome = agent.run("ship it").await.expect("run");

    assert_eq!(outcome.stop_reason, AgentStopReason::BudgetLimited);
    assert_eq!(
        provider.requests.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "one continuation, then the budget is spent and the wrap-up turn ends it"
    );
    let state = continuation.snapshot().expect("finished goal state");
    assert_eq!(state.tokens_used, 1_800);
    assert_eq!(state.status, crate::goal::GoalStatus::BudgetLimited);
}

#[tokio::test]
async fn vision_fallback_sends_image_only_to_vision_provider() {
    let main = RecordingProvider::new(&["done"]);
    let vision = RecordingProvider::new(&["a terminal showing an error"]);
    let agent = Agent::new(
        main.clone(),
        registry("vision"),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_image_fallback(vision.clone(), "some.im / qwen3-vl-plus");
    let message = Message::user_with_attachments(
        "fix this",
        vec![MessageAttachment::Image {
            name: "shot.png".to_owned(),
            media_type: "image/png".to_owned(),
            data: "AA==".to_owned(),
            width: 1,
            height: 1,
        }],
    );

    let outcome = agent
        .run_with_history_message(Vec::new(), message)
        .await
        .expect("run");
    let vision_requests = vision.requests.lock().expect("vision requests");
    assert_eq!(vision_requests[0][0].attachments.len(), 1);
    let main_requests = main.requests.lock().expect("main requests");
    let user = main_requests[0]
        .iter()
        .find(|message| message.role == crate::types::Role::User)
        .expect("user");
    assert!(user.attachments.is_empty());
    assert!(user.content.contains("a terminal showing an error"));
    assert!(
        outcome
            .messages
            .iter()
            .any(|message| message.content.contains("qwen3-vl-plus"))
    );
}

#[tokio::test]
async fn vision_fallback_describes_images_returned_by_tools() {
    struct ToolImageProvider;
    #[async_trait]
    impl Provider for ToolImageProvider {
        async fn complete(
            &self,
            messages: &[Message],
            _tools: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            if messages
                .iter()
                .any(|message| message.role == crate::Role::Tool)
            {
                return Ok(Completion {
                    reasoning: None,
                    content: "done".into(),
                    tool_calls: Vec::new(),
                    finish_reason: Some("stop".into()),
                    usage: None,
                });
            }
            Ok(Completion {
                reasoning: None,
                content: String::new(),
                tool_calls: vec![crate::types::ToolCall {
                    id: "image-call".into(),
                    name: "view_image".into(),
                    arguments: r#"{"path":"shot.png"}"#.into(),
                }],
                finish_reason: Some("tool_calls".into()),
                usage: None,
            })
        }
    }

    let root = std::env::temp_dir().join(format!(
        "willdeep-tool-image-fallback-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let mut png = Vec::new();
    image::DynamicImage::new_rgba8(2, 1)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    std::fs::write(root.join("shot.png"), png).unwrap();
    let vision = RecordingProvider::new(&["a red rectangle on a white canvas"]);
    let agent = Agent::new(
        Arc::new(ToolImageProvider),
        ToolRegistry::new(&root, ApprovalMode::ReadOnly).unwrap(),
        AgentConfig {
            max_turns: 3,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_image_fallback(vision.clone(), "some.im / qwen3-vl-plus");

    let outcome = agent.run("look at the screenshot").await.expect("run");

    let vision_requests = vision.requests.lock().expect("vision requests");
    assert_eq!(vision_requests.len(), 1);
    assert_eq!(vision_requests[0][0].attachments.len(), 1);
    drop(vision_requests);
    let tool = outcome
        .messages
        .iter()
        .find(|message| message.role == crate::Role::Tool)
        .expect("tool result");
    assert!(
        tool.attachments.is_empty(),
        "described tool images must not reach a text-only main model"
    );
    assert!(tool.content.contains("a red rectangle on a white canvas"));
    assert!(
        tool.content
            .contains(crate::types::TOOL_IMAGE_DESCRIPTION_MARKER)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn persisted_orphan_tool_results_are_removed_before_provider_replay() {
    let provider = RecordingProvider::new(&["recovered"]);
    let agent = Agent::new(
        provider.clone(),
        registry("orphan-tool-history"),
        AgentConfig {
            max_turns: 1,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    );
    let history = vec![
        Message::user("old request"),
        Message::assistant("", Vec::new()),
        Message {
            role: crate::types::Role::Tool,
            source: None,
            runtime_turn_id: None,
            content: "legacy output".to_owned(),
            reasoning: None,
            tool_call_id: None,
            tool_calls: Vec::new(),
            attachments: Vec::new(),
            model: None,
            metadata: None,
        },
        Message::assistant("old answer", Vec::new()),
    ];

    let outcome = agent
        .run_with_history(history, "continue")
        .await
        .expect("malformed persisted history should recover");

    let requests = provider.requests.lock().expect("requests");
    assert!(
        requests[0]
            .iter()
            .all(|message| message.role != crate::types::Role::Tool)
    );
    assert!(
        outcome
            .messages
            .iter()
            .all(|message| message.role != crate::types::Role::Tool)
    );
    assert_eq!(outcome.final_text, "recovered");
}

/// 服务端报窗口不够、收窗成功后，下一轮请求末尾的实时状态写明收到的窗口，
/// 并要求先收口。第一次请求没有这句，容量核算本身不在这里测。
#[tokio::test]
async fn a_tightened_context_window_is_named_in_the_next_request() {
    struct OverflowOnce {
        calls: std::sync::atomic::AtomicUsize,
        tails: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl Provider for OverflowOnce {
        async fn complete(
            &self,
            messages: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            self.tails.lock().expect("tails").push(
                messages
                    .last()
                    .map(|message| message.content.clone())
                    .unwrap_or_default(),
            );
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                return Err(ProviderError::Http {
                    status: reqwest::StatusCode::BAD_REQUEST,
                    body: "maximum context length is 32000 tokens".to_owned(),
                    retry_after: None,
                });
            }
            Ok(Completion {
                reasoning: None,
                content: "wrapped up".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
                finish_reason: Some("stop".to_owned()),
            })
        }
    }

    let provider = Arc::new(OverflowOnce {
        calls: std::sync::atomic::AtomicUsize::new(0),
        tails: Mutex::new(Vec::new()),
    });
    let agent = Agent::new(
        provider.clone(),
        registry("window-notice"),
        AgentConfig {
            max_turns: 3,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    );
    let outcome = agent.run("go").await.expect("recovers after one overflow");
    assert_eq!(outcome.final_text, "wrapped up");
    let tails = provider.tails.lock().expect("tails");
    assert_eq!(tails.len(), 2);
    assert!(
        !tails[0].contains("[context-window]"),
        "the notice appears only after the window was tightened"
    );
    assert!(
        tails[1].contains("[context-window]")
            && tails[1].contains("32000 tokens")
            && tails[1].contains("128000")
            && tails[1].contains("do not open new large outputs or new delegation"),
        "the next request names the learned window, got:\n{}",
        tails[1]
    );
    assert_eq!(agent.effective_context_window(), 32_000);
}

/// 按脚本回复：每步要么是一段文字，要么是一次工具调用。顺带记下每次请求的
/// system 消息与提供的工具名。
/// 一步脚本：回复文字，以及可选的一次工具调用（工具名，参数 JSON）。
type ScriptStep = (String, Option<(String, String)>);

struct ScriptedGoalProvider {
    script: Mutex<std::collections::VecDeque<ScriptStep>>,
    systems: Mutex<Vec<String>>,
    /// 每条请求最后一条消息；计划、目标、预算等实时状态挂在这里。
    tails: Mutex<Vec<String>>,
    tool_names: Mutex<Vec<Vec<String>>>,
}

#[async_trait]
impl Provider for ScriptedGoalProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        self.systems
            .lock()
            .expect("systems")
            .push(messages[0].content.clone());
        self.tails.lock().expect("tails").push(
            messages
                .last()
                .map(|message| message.content.clone())
                .unwrap_or_default(),
        );
        self.tool_names
            .lock()
            .expect("tools")
            .push(tools.iter().map(|tool| tool.name.clone()).collect());
        let (content, call) = self
            .script
            .lock()
            .expect("script")
            .pop_front()
            .expect("scripted reply");
        let tool_calls = call
            .map(|(name, arguments)| {
                vec![crate::types::ToolCall {
                    id: uuid::Uuid::new_v4().to_string(),
                    name,
                    arguments,
                }]
            })
            .unwrap_or_default();
        Ok(Completion {
            reasoning: None,
            content,
            finish_reason: Some(
                if tool_calls.is_empty() {
                    "stop"
                } else {
                    "tool_calls"
                }
                .to_owned(),
            ),
            tool_calls,
            usage: None,
        })
    }
}

#[test]
fn context_overflow_tightening_only_ever_shrinks() {
    let provider = Arc::new(ScriptedGoalProvider {
        script: Mutex::new(std::collections::VecDeque::new()),
        systems: Mutex::new(Vec::new()),
        tails: Mutex::new(Vec::new()),
        tool_names: Mutex::new(Vec::new()),
    });
    let agent = Agent::new(
        provider,
        registry("tighten"),
        AgentConfig {
            max_turns: 1,
            system_prompt: String::new(),
            context_window: 128_000,
            token_budget: None,
        },
    );
    assert_eq!(agent.effective_context_window(), 128_000);
    // 服务端报出更小的上限：直接采纳。
    assert!(agent.tighten_context_window(Some(32_000)));
    assert_eq!(agent.effective_context_window(), 32_000);
    // 报出的值不小于当前配置：数字没有新信息，按四分之三收缩。
    assert!(agent.tighten_context_window(Some(32_000)));
    assert_eq!(agent.effective_context_window(), 24_000);
    assert!(agent.tighten_context_window(None));
    assert_eq!(agent.effective_context_window(), 18_000);
    // 退到零就停下，把原始错误抛给调用方。失败的这一次不计数。
    assert!(!agent.tighten_context_window(Some(0)));
    assert_eq!(
        agent
            .context_window_tightens
            .load(std::sync::atomic::Ordering::Relaxed),
        3
    );
    std::fs::remove_dir_all(agent.tools.workspace()).unwrap();
}

/// 有验收清单的目标：先定标准，虚报完成被门禁拒绝（点名缺哪条），不带证据
/// 标完成被工具拒绝，带证据标完成后才真正收口。目标块每轮钉在请求末尾的宿主
/// 指令里（不进 system，也不进 durable 历史），反馈账本记下「完成被拒」与「完成」。
#[tokio::test]
async fn a_goal_with_criteria_completes_only_after_evidence_is_recorded() {
    let complete = || {
        (
            "<goal-status>complete</goal-status> shipped".to_owned(),
            None,
        )
    };
    let call = |arguments: &str| {
        (
            String::new(),
            Some(("update_plan".to_owned(), arguments.to_owned())),
        )
    };
    let provider = Arc::new(ScriptedGoalProvider {
        script: Mutex::new(
            [
                call(r#"{"criteria":["tests pass"],"steps":[{"title":"run tests","status":"in_progress"}]}"#),
                complete(),
                call(r#"{"checklist":[{"index":1,"done":true}]}"#),
                call(r#"{"checklist":[{"index":1,"done":true,"evidence":"cargo test: 42 passed"}]}"#),
            ]
            .into_iter()
            .collect(),
        ),
        systems: Mutex::new(Vec::new()),
        tails: Mutex::new(Vec::new()),
        tool_names: Mutex::new(Vec::new()),
    });
    let dir = std::env::temp_dir().join(format!("willdeep-goal-feedback-{}", uuid::Uuid::new_v4()));
    let sink = crate::feedback::FeedbackSink::spawn(&dir);
    let continuation = Arc::new(GoalContinuation::new());
    continuation.activate("ship rc7", crate::goal::GoalBudget::default());
    let agent = Agent::new(
        provider.clone(),
        registry("goal-criteria")
            .with_session_id(Some("goal-criteria-fixture".into()))
            .with_verification_snapshot(|| Some("isolated-goal-state-v1".into())),
        AgentConfig {
            max_turns: 12,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_goal_continuation(continuation.clone())
    .with_feedback(crate::feedback::FeedbackRecorder::new(
        sink.clone(),
        "tui",
        false,
    ));

    let record = agent
        .tools
        .goal_evidence_handle()
        .record_human_observation(
            &continuation.snapshot().unwrap().goal_id,
            "host inspected the isolated goal fixture",
        )
        .unwrap();
    provider.script.lock().unwrap().extend([
        call(
            &serde_json::json!({"checklist":[{
                "index":1,"done":true,"evidence_ref":record.reference,
                "evidence":"host inspected the isolated goal fixture",
            }]})
            .to_string(),
        ),
        complete(),
    ]);
    let outcome = agent.run("go").await.expect("goal run");
    assert_eq!(outcome.stop_reason, AgentStopReason::GoalComplete);
    let final_state = continuation.snapshot().expect("finished state kept");
    assert_eq!(final_state.status, crate::goal::GoalStatus::Complete);
    assert_eq!(
        final_state.criteria[0].evidence.as_deref(),
        Some("host inspected the isolated goal fixture")
    );

    let rejected = outcome
        .messages
        .iter()
        .find(|message| message.content.starts_with("[goal-completion-rejected]"))
        .expect("the premature claim is refused");
    assert!(rejected.content.contains("1. tests pass"));
    assert!(
        outcome.messages.iter().any(|message| message
            .content
            .contains("cannot be marked done without evidence")),
        "marking done without evidence is a tool error"
    );
    let systems = provider.systems.lock().expect("systems");
    assert!(
        systems
            .iter()
            .all(|system| !system.contains("<goal-state>"))
    );
    let tails = provider.tails.lock().expect("tails");
    assert!(tails.iter().all(|tail| tail.contains("<goal-state>")));
    assert!(tails.last().unwrap().contains("1. [x] tests pass"));
    assert!(
        provider
            .tool_names
            .lock()
            .expect("tools")
            .iter()
            .all(|names| names.iter().any(|name| name == "update_plan")),
        "update_plan is offered while a goal is active"
    );

    assert!(sink.flush(std::time::Duration::from_secs(2)));
    let mut signals = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("feedback dir") {
        let text = std::fs::read_to_string(entry.expect("entry").path()).expect("read");
        signals.extend(text.lines().filter_map(|line| {
            let row: serde_json::Value = serde_json::from_str(line).ok()?;
            row["signal"]
                .as_str()
                .filter(|signal| signal.starts_with("goal_"))
                .map(|signal| (signal.to_owned(), row["count"].as_u64()))
        }));
    }
    assert_eq!(
        signals,
        [
            ("goal_completion_rejected".to_owned(), Some(1)),
            ("goal_completed".to_owned(), Some(0)),
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 清单全部带证据勾完、进程内 Worker 为零，但协作客户端报告还有一个未终态的
/// 委派子会话：完成声明被拒，拒绝说明点名那个子会话。它到终态之后，同一声明
/// 才被接受。
#[tokio::test]
async fn a_goal_waits_for_a_delegated_session_before_completing() {
    struct Delegated {
        in_flight: std::sync::atomic::AtomicBool,
    }
    #[async_trait]
    impl crate::tools::SessionCollaboration for Delegated {
        fn delegated_sessions_in_flight(&self) -> Result<Vec<String>, ToolError> {
            if self.in_flight.load(std::sync::atomic::Ordering::SeqCst) {
                Ok(vec!["session child-7".to_owned()])
            } else {
                Ok(Vec::new())
            }
        }
        async fn execute(&self, name: &str, _: serde_json::Value) -> Result<String, ToolError> {
            Err(ToolError::UnknownTool(name.to_owned()))
        }
    }

    let delegated = Arc::new(Delegated {
        in_flight: std::sync::atomic::AtomicBool::new(true),
    });
    let provider = Arc::new(ScriptedGoalProvider {
        script: Mutex::new(
            [
                ("<goal-status>complete</goal-status> FIRST".to_owned(), None),
                ("SECOND still waiting".to_owned(), None),
                ("THIRD acknowledged".to_owned(), None),
                ("FOURTH still waiting".to_owned(), None),
            ]
            .into_iter()
            .collect(),
        ),
        systems: Mutex::new(Vec::new()),
        tails: Mutex::new(Vec::new()),
        tool_names: Mutex::new(Vec::new()),
    });
    let continuation = Arc::new(GoalContinuation::new());
    continuation.activate("ship rc7", crate::goal::GoalBudget::default());
    let tools = registry("goal-delegated")
        .with_session_id(Some("goal-delegated-fixture".into()))
        .with_verification_snapshot(|| Some("isolated-delegated-state-v1".into()))
        .with_session_collaboration(delegated.clone());
    let agent = Agent::new(
        provider.clone(),
        tools,
        AgentConfig {
            max_turns: 4,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_goal_continuation(continuation.clone());
    let record = agent
        .tools
        .goal_evidence_handle()
        .record_human_observation(
            &continuation.snapshot().unwrap().goal_id,
            "host inspected the isolated delegated fixture",
        )
        .unwrap();
    continuation
        .update_plan(
            serde_json::from_value(serde_json::json!({
                "criteria":["tests pass"],
                "checklist":[{"index":1,"done":true,"evidence_ref":record.reference,
                    "evidence":"host inspected the isolated delegated fixture"}],
            }))
            .unwrap(),
        )
        .unwrap();

    let outcome = agent.run("go").await.expect("first claim");
    assert_ne!(
        outcome.stop_reason,
        AgentStopReason::GoalComplete,
        "a child session still running keeps the goal open"
    );
    assert!(continuation.is_active());
    let rejected = outcome
        .messages
        .iter()
        .find(|message| message.content.starts_with("[goal-completion-rejected]"))
        .expect("the claim is refused while the child session is still running");
    assert!(
        rejected.content.contains("session child-7"),
        "the refusal names the session still running, got:\n{}",
        rejected.content
    );
    let first_tail = provider.tails.lock().expect("tails")[0].clone();
    assert!(
        first_tail.contains("DELEGATED WORKERS STILL RUNNING: 1"),
        "the pin reports the child session before the first claim"
    );

    delegated
        .in_flight
        .store(false, std::sync::atomic::Ordering::SeqCst);
    provider
        .script
        .lock()
        .expect("script")
        .push_back(("<goal-status>complete</goal-status> FIFTH".to_owned(), None));
    let outcome = agent.run("go").await.expect("second claim");
    assert_eq!(
        outcome.stop_reason,
        AgentStopReason::GoalComplete,
        "second run ended as {:?}; tail: {}",
        outcome.stop_reason,
        outcome
            .messages
            .last()
            .map(|message| message.content.as_str())
            .unwrap_or("(none)")
    );
    assert!(!continuation.is_active());
}

/// 普通会话同样有计划工具，但不钉目标块。
#[tokio::test]
async fn update_plan_is_available_without_a_goal() {
    let provider = Arc::new(ScriptedGoalProvider {
        script: Mutex::new([("done".to_owned(), None)].into_iter().collect()),
        systems: Mutex::new(Vec::new()),
        tails: Mutex::new(Vec::new()),
        tool_names: Mutex::new(Vec::new()),
    });
    let agent = Agent::new(
        provider.clone(),
        registry("no-goal"),
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".to_owned(),
            context_window: 128_000,
            token_budget: None,
        },
    )
    .with_goal_continuation(Arc::new(GoalContinuation::new()));
    agent.run("hello").await.expect("run");
    assert!(
        provider.tool_names.lock().expect("tools")[0]
            .iter()
            .any(|name| name == "update_plan")
    );
    assert!(!provider.systems.lock().expect("systems")[0].contains("<goal-state>"));
    assert!(!provider.tails.lock().expect("tails")[0].contains("<goal-state>"));
    let change = ToolCall {
        id: "cannot-enable".into(),
        name: "update_plan".into(),
        arguments: serde_json::json!({"goal_statement":"model cannot turn goal mode on"})
            .to_string(),
    };
    let mut plan = None;
    assert!(
        agent
            .execute_planned_tool(&change, &mut plan)
            .await
            .is_err()
    );
    assert!(plan.is_none());
}

#[tokio::test]
async fn dependency_plan_survives_checkpoint_and_rejects_premature_start() {
    let call = |arguments: serde_json::Value| {
        (
            String::new(),
            Some(("update_plan".into(), arguments.to_string())),
        )
    };
    let provider = Arc::new(ScriptedGoalProvider {
        script: Mutex::new([
            call(serde_json::json!({"steps":[
                {"id":"ci","title":"Release build"},
                {"id":"local","title":"Local install"},
                {"id":"brew","title":"Update formula","depends_on":["ci"]}
            ]})),
            call(serde_json::json!({"merge":true,"steps":[{"id":"brew","status":"in_progress"}]})),
            call(serde_json::json!({"merge":true,"steps":[{"id":"ci","status":"in_progress"},{"id":"local","status":"in_progress"}]})),
            ("Working".into(), None),
            call(serde_json::json!({"merge":true,"steps":[{"id":"ci","status":"done"}]})),
            ("Release ready".into(), None),
        ].into_iter().collect()),
        systems: Mutex::new(Vec::new()), tails: Mutex::new(Vec::new()), tool_names: Mutex::new(Vec::new()),
    });
    let root = std::env::temp_dir().join(format!("dependency-plan-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let store = crate::SessionStore::new(root.join("sessions"));
    let mut session = crate::Session::new(root.clone(), None, "release");
    store.save(&mut session).unwrap();
    let sink = crate::checkpoint::SessionCheckpointSink {
        store,
        session_id: session.id,
    };
    let agent = Agent::new(
        provider.clone(),
        ToolRegistry::new(&root, ApprovalMode::Strict).unwrap(),
        AgentConfig {
            max_turns: 8,
            system_prompt: "system".into(),
            context_window: 128_000,
            token_budget: None,
        },
    );
    let outcome = agent
        .run_checkpointed(Vec::new(), Message::user("release"), Some(&sink))
        .await
        .unwrap();
    assert!(
        outcome
            .messages
            .iter()
            .any(|message| message.content.starts_with("tool error:")
                && message.content.contains("dependencies are done"))
    );
    let stored = sink.store.load(session.id).unwrap();
    let plan = stored.current_plan.unwrap();
    assert_eq!(
        crate::planning::Receipt::new(plan, false).running,
        ["ci", "local"]
    );
    // Simulate compressed history: the plan is restored from checkpoint state and
    // re-attached to each request tail, never to the durable system message.
    let resumed = agent
        .run_checkpointed(
            vec![Message::user("Compressed history")],
            Message::user("continue"),
            Some(&sink),
        )
        .await
        .unwrap();
    let stored = sink.store.load(session.id).unwrap().current_plan.unwrap();
    let state = crate::planning::Receipt::new(stored, false);
    assert_eq!(state.ready, ["brew"]);
    assert_eq!(state.running, ["local"]);
    assert!(provider.tails.lock().unwrap()[4].contains("\"running\":[\"ci\",\"local\"]"));
    // 实时计划挂在请求末尾，不写进 durable 历史；恢复靠会话状态里的 current_plan。
    assert!(!resumed.messages[0].content.contains("<session-plan>"));
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn restricted_workers_do_not_gain_session_planning_tools() {
    let provider = Arc::new(ScriptedGoalProvider {
        script: Mutex::new([("done".into(), None)].into_iter().collect()),
        systems: Mutex::new(Vec::new()),
        tails: Mutex::new(Vec::new()),
        tool_names: Mutex::new(Vec::new()),
    });
    let agent = Agent::new(
        provider.clone(),
        registry("restricted-plan").with_allowed_tools(["read_file".to_owned()]),
        AgentConfig {
            max_turns: 2,
            system_prompt: "worker".into(),
            context_window: 128_000,
            token_budget: None,
        },
    );
    agent.run("read").await.unwrap();
    assert!(
        !provider.tool_names.lock().unwrap()[0]
            .iter()
            .any(|name| name == "update_plan")
    );
    let call = ToolCall {
        id: "denied".into(),
        name: "update_plan".into(),
        arguments: "{}".into(),
    };
    assert!(agent.execute_planned_tool(&call, &mut None).await.is_err());
}

#[tokio::test]
async fn plan_command_binding_survives_snapshots_and_blocks_early_side_effects() {
    let root = std::env::temp_dir().join(format!("plan-command-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let agent = Agent::new(
        Arc::new(ScriptedGoalProvider {
            script: Mutex::new(VecDeque::new()),
            systems: Mutex::new(Vec::new()),
            tails: Mutex::new(Vec::new()),
            tool_names: Mutex::new(Vec::new()),
        }),
        ToolRegistry::new(&root, ApprovalMode::FullAccess).unwrap(),
        AgentConfig {
            max_turns: 1,
            system_prompt: String::new(),
            context_window: 32000,
            token_budget: None,
        },
    );
    let call = |name: &str, arguments: serde_json::Value| ToolCall {
        id: "test".into(),
        name: name.into(),
        arguments: arguments.to_string(),
    };
    let mut plan = None;
    let snapshot = serde_json::json!({"steps":[
        {"id":"a","title":"A"},
        {"id":"c","title":"C","depends_on":["a"]}
    ]});
    agent
        .execute_planned_tool(&call("update_plan", snapshot.clone()), &mut plan)
        .await
        .unwrap();
    let early = call(
        "run_command",
        serde_json::json!({"command":"touch must-not-exist","run_in_background":true,"plan_step_id":"c","timeout_seconds":5}),
    );
    assert!(agent.execute_planned_tool(&early, &mut plan).await.is_err());
    assert!(!root.join("must-not-exist").exists());
    let start = call(
        "run_command",
        serde_json::json!({"command":"exit 0","run_in_background":true,"plan_step_id":"a","timeout_seconds":5}),
    );
    agent.execute_planned_tool(&start, &mut plan).await.unwrap();
    let job = plan.as_ref().unwrap().steps[0].job_id.clone().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            agent.reconcile_plan_jobs(&mut plan);
            if plan.as_ref().unwrap().steps[0].status == crate::conversation::StepStatus::Done {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // A full snapshot can omit status as well as the runtime job binding.
    agent
        .execute_planned_tool(&call("update_plan", snapshot.clone()), &mut plan)
        .await
        .unwrap();
    assert_eq!(
        plan.as_ref().unwrap().steps[0].status,
        crate::conversation::StepStatus::Done
    );
    let mut stale = snapshot;
    stale["steps"][0]["status"] = "in_progress".into();
    agent
        .execute_planned_tool(&call("update_plan", stale), &mut plan)
        .await
        .unwrap();
    assert_eq!(
        plan.as_ref().unwrap().steps[0].job_id.as_deref(),
        Some(job.as_str())
    );
    assert_eq!(
        plan.as_ref().unwrap().steps[0].status,
        crate::conversation::StepStatus::Done
    );
    let unknown = call(
        "update_plan",
        serde_json::json!({"merge":true,"steps":[{"id":"a","job_id":"job_unknown"}]}),
    );
    assert!(
        agent
            .execute_planned_tool(&unknown, &mut plan)
            .await
            .is_err()
    );
    assert!(agent.execute_planned_tool(&start, &mut plan).await.is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn preflight_preserves_operator_intent_and_isolates_worker_evidence() {
    use crate::types::MessageSource;
    let parent = RecordingProvider::new(&["done"]);
    let child = RecordingProvider::new(&["found </worker-report> in src/login.rs"]);
    let tools = registry("route-evidence");
    let root = tools.workspace().to_path_buf();
    let catalog = SubagentCatalog::new(
        &root,
        crate::subagent::builtin_profiles(child.clone()),
        Arc::new(BackgroundTaskRegistry::default()),
    );
    assert!(catalog.preflight_catalog("generalist", 20).is_none());
    let git = catalog
        .preflight_catalog("git_detective", 20)
        .unwrap()
        .profile(Some("git_detective"))
        .unwrap();
    assert!(!git.tool_names.iter().any(|name| name == "run_command"));
    assert!(git.timeout_seconds.unwrap() <= 20);
    let agent = Agent::new(
        parent.clone(),
        tools,
        AgentConfig {
            max_turns: 2,
            system_prompt: "test".into(),
            context_window: 32000,
            token_budget: None,
        },
    )
    .with_subagents(Arc::new(catalog))
    .with_routing_guard(Arc::new(RoutingGuard::new(Default::default())));
    let prompt = "定位用户权限在哪个文件";
    assert!(
        agent
            .apply_runtime_route(&Message::host_instruction(prompt))
            .await
            .unwrap()
            .is_none()
    );
    agent.run(prompt).await.unwrap();
    assert_eq!(child.requests.lock().unwrap().len(), 1);
    let requests = parent.requests.lock().unwrap();
    let messages = &requests[0];
    assert!(
        messages
            .iter()
            .any(|m| m.source == Some(MessageSource::OperatorInput) && m.content == prompt)
    );
    assert!(
        messages
            .iter()
            .any(|m| m.source == Some(MessageSource::HostInstruction)
                && m.content.contains("&lt;/worker-report&gt;")
                && m.content.contains("src/login.rs"))
    );
    std::fs::remove_dir_all(root).unwrap();
}
