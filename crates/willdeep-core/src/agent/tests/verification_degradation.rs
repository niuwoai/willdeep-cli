use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use super::super::*;
use crate::provider::Provider;
use crate::tools::{ApprovalMode, RunVerification, ToolError, ToolRegistry};
use crate::types::{Completion, Message, MessageAttachment, ToolCall, ToolDefinition};
use crate::{VerificationIssue, VerificationIssueKind, VerificationState};

struct ScriptedProvider {
    completions: Mutex<VecDeque<Completion>>,
    requests: Mutex<Vec<(Vec<Message>, Vec<ToolDefinition>)>>,
}

impl ScriptedProvider {
    fn replies(texts: &[&str]) -> Arc<Self> {
        Self::completions(
            texts
                .iter()
                .map(|text| Completion {
                    reasoning: None,
                    content: (*text).to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                    finish_reason: Some("stop".into()),
                })
                .collect(),
        )
    }

    fn completions(items: Vec<Completion>) -> Arc<Self> {
        Arc::new(Self {
            completions: Mutex::new(items.into()),
            requests: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl Provider for ScriptedProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        self.requests
            .lock()
            .unwrap()
            .push((messages.to_vec(), tools.to_vec()));
        Ok(self
            .completions
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Completion {
                reasoning: None,
                content: "ok".into(),
                tool_calls: Vec::new(),
                usage: None,
                finish_reason: Some("stop".into()),
            }))
    }
}

struct CollectingSink {
    events: Mutex<Vec<AgentEvent>>,
}

impl CollectingSink {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
        })
    }

    fn verification_events(&self) -> Vec<VerificationState> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                AgentEvent::VerificationStateChanged { state } => Some(state.clone()),
                _ => None,
            })
            .collect()
    }
}

#[async_trait]
impl EventSink for CollectingSink {
    async fn emit(&self, event: AgentEvent) {
        self.events.lock().unwrap().push(event);
    }
}

fn temp_workspace(tag: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("willdeep-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("README.md"), "# Original\n").unwrap();
    root
}

fn base_config() -> AgentConfig {
    AgentConfig {
        max_turns: 4,
        system_prompt: "system".into(),
        context_window: 128_000,
        token_budget: None,
    }
}

#[tokio::test]
async fn snapshot_failure_allows_read_only_conversation() {
    let root = temp_workspace("snapshot-fail-chat");
    let provider = ScriptedProvider::replies(&["I can explain the Git error.", "Plain workspace."]);
    let sink = CollectingSink::new();
    let agent = Agent::new(
        provider.clone(),
        ToolRegistry::new(&root, ApprovalMode::FullAccess)
            .unwrap()
            .with_fallible_verification_snapshot(|| Err("unreadable repository".into())),
        base_config(),
    )
    .with_event_sink(sink.clone());

    let outcome = agent.run("这是什么意思？").await.unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
    assert_eq!(outcome.final_text, "I can explain the Git error.");
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    let events = sink.verification_events();
    assert_eq!(events.len(), 1);
    assert!(events[0].is_degraded_or_unavailable());

    // Unsupported (non-Git) workspace keeps full existing behavior with zero degradation events.
    let sink2 = CollectingSink::new();
    let agent2 = Agent::new(
        provider.clone(),
        ToolRegistry::new(&root, ApprovalMode::FullAccess)
            .unwrap()
            .with_fallible_verification_snapshot(|| Ok(None)),
        base_config(),
    )
    .with_event_sink(sink2.clone());
    let outcome2 = agent2.run("answer a question").await.unwrap();
    assert_eq!(outcome2.stop_reason, AgentStopReason::Finished);
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert!(sink2.verification_events().is_empty());

    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn snapshot_failure_preserves_user_message() {
    let root = temp_workspace("snapshot-preserves-msg");
    let provider = ScriptedProvider::replies(&["Got your message and image."]);
    let agent = Agent::new(
        provider.clone(),
        ToolRegistry::new(&root, ApprovalMode::FullAccess)
            .unwrap()
            .with_verification_state_probe(|| {
                VerificationState::degraded(
                    Some("diff-partial".into()),
                    vec![VerificationIssue::new(
                        VerificationIssueKind::BrokenWorktree,
                        Some(".scratch/fix-cpu-toolbridge".into()),
                        "Referenced Git directory no longer exists",
                        true,
                    )],
                    1,
                )
            }),
        base_config(),
    );

    let message = Message::user_with_attachments(
        "请看截图解释这个错误",
        vec![MessageAttachment::Image {
            name: "error.png".into(),
            media_type: "image/png".into(),
            data: "iVBORw0KGgo=".into(),
            width: 1,
            height: 1,
        }],
    );
    let outcome = agent
        .run_with_history_message(Vec::new(), message)
        .await
        .unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let (sent_messages, sent_tools) = &requests[0];
    let user_msg = sent_messages
        .iter()
        .find(|m| m.role == crate::types::Role::User && m.content.contains("请看截图解释这个错误"))
        .expect("user message preserved");
    assert_eq!(user_msg.attachments.len(), 1, "image attachment preserved");

    let runtime_tail = sent_messages.last().expect("runtime context tail");
    assert!(
        runtime_tail
            .content
            .contains("<workspace-verification-status>"),
        "structured verification context must reach model: {}",
        runtime_tail.content
    );
    assert!(runtime_tail.content.contains("broken_worktree"));
    assert!(runtime_tail.content.contains(".scratch/fix-cpu-toolbridge"));
    assert!(runtime_tail.content.contains("\"can_write\":false"));

    // Mutating tools are excluded from schema definitions in degraded mode.
    let tool_names: Vec<&str> = sent_tools.iter().map(|t| t.name.as_str()).collect();
    assert!(tool_names.contains(&"read_file"));
    assert!(tool_names.contains(&"list_worktrees"));
    assert!(tool_names.contains(&"workspace_verification_status"));
    assert!(!tool_names.contains(&"edit_file"));
    assert!(!tool_names.contains(&"create_file"));
    assert!(!tool_names.contains(&"run_command"));
    assert!(!tool_names.contains(&"spawn_agent"));

    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn snapshot_failure_blocks_unverified_mutations() {
    let root = temp_workspace("snapshot-blocks-mutations");
    let tools = ToolRegistry::new(&root, ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_state_probe(|| {
            VerificationState::degraded(
                Some("diff-partial".into()),
                vec![VerificationIssue::new(
                    VerificationIssueKind::BrokenWorktree,
                    Some(".scratch/fix-cpu-toolbridge".into()),
                    "stale worktree",
                    true,
                )],
                1,
            )
        });
    tools.refresh_verification_state();

    // Direct runtime tool-layer enforcement even if a model hallucinates a call.
    for (name, arguments) in [
        (
            "edit_file",
            serde_json::json!({"path":"README.md","old_string":"Original","new_string":"Hacked"}),
        ),
        (
            "create_file",
            serde_json::json!({"path":"new.txt","content":"bad"}),
        ),
        (
            "file_changes",
            serde_json::json!({"operation":"apply","changes":[]}),
        ),
        (
            "run_command",
            serde_json::json!({"command":"echo hi > README.md"}),
        ),
        (
            "call_mcp_tool",
            serde_json::json!({"name":"mcp__demo__write","arguments":{}}),
        ),
        (
            "create_worktree",
            serde_json::json!({"branch":"temp-branch"}),
        ),
    ] {
        let err = tools
            .execute(&ToolCall {
                id: format!("call-{name}"),
                name: name.into(),
                arguments: arguments.to_string(),
            })
            .await
            .expect_err(&format!("{name} must be blocked in degraded mode"));
        assert!(
            matches!(err, ToolError::VerificationDegraded { .. }),
            "expected VerificationDegraded for {name}, got {err:?}"
        );
    }

    // Read-only tools and diagnostics still work in degraded mode.
    let read_out = tools
        .execute(&ToolCall {
            id: "call-read".into(),
            name: "read_file".into(),
            arguments: serde_json::json!({"path":"README.md"}).to_string(),
        })
        .await
        .expect("read_file must work in degraded mode");
    assert!(read_out.text.contains("Original"));

    let diag_out = tools
        .execute(&ToolCall {
            id: "call-diag".into(),
            name: "workspace_verification_status".into(),
            arguments: serde_json::json!({}).to_string(),
        })
        .await
        .expect("workspace_verification_status must work");
    assert!(diag_out.text.contains("broken_worktree"));
    assert!(diag_out.text.contains(".scratch/fix-cpu-toolbridge"));

    // Verify Agent layer also blocks hallucinated mutating calls (including spawn_agent) and still finishes gracefully.
    let provider = ScriptedProvider::completions(vec![
        Completion {
            reasoning: None,
            content: "Let me try editing and spawning.".into(),
            tool_calls: vec![
                ToolCall {
                    id: "tc-edit".into(),
                    name: "edit_file".into(),
                    arguments: serde_json::json!({
                        "path": "README.md",
                        "old_string": "Original",
                        "new_string": "Changed"
                    })
                    .to_string(),
                },
                ToolCall {
                    id: "tc-spawn".into(),
                    name: "spawn_agent".into(),
                    arguments: serde_json::json!({
                        "prompt": "edit README.md",
                        "profile": "generalist"
                    })
                    .to_string(),
                },
            ],
            usage: None,
            finish_reason: Some("tool_calls".into()),
        },
        Completion {
            reasoning: None,
            content: "Cannot edit README while Git verification is degraded.".into(),
            tool_calls: Vec::new(),
            usage: None,
            finish_reason: Some("stop".into()),
        },
    ]);
    let agent = Agent::new(provider, tools, base_config());
    let outcome = agent.run("帮我修改 README").await.unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
    assert!(outcome.final_text.contains("degraded"));
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "# Original\n",
        "file must remain untouched"
    );

    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn broken_nested_worktree_degrades_verification() {
    let root = temp_workspace("broken-nested-wt");
    let state = VerificationState::degraded(
        Some("diff-partial-abc".into()),
        vec![
            VerificationIssue::new(
                VerificationIssueKind::BrokenWorktree,
                Some(".scratch/fix-cpu-toolbridge".into()),
                "Referenced Git directory no longer exists",
                true,
            ),
            VerificationIssue::new(
                VerificationIssueKind::BrokenAlternates,
                Some(".scratch/release-build/SourcePackages/checkouts/Sparkle".into()),
                "Git objects/info/alternates target does not exist",
                true,
            ),
        ],
        2,
    );
    assert!(state.is_degraded_or_unavailable());
    assert!(state.trusted_snapshot_id().is_none());
    assert_eq!(state.partial_snapshot_id(), Some("diff-partial-abc"));
    assert_eq!(state.total_issues(), 2);
    assert!(state.to_legacy_result().is_err());

    let tools = ToolRegistry::new(&root, ApprovalMode::Smart)
        .unwrap()
        .with_verification_state_probe(move || state.clone());
    let provider = ScriptedProvider::replies(&["Found broken worktree and alternates."]);
    let agent = Agent::new(provider.clone(), tools, base_config());
    let outcome = agent.run("为什么这个项目的 Git 有问题？").await.unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
    let tail = provider.requests.lock().unwrap()[0]
        .0
        .last()
        .unwrap()
        .content
        .clone();
    assert!(tail.contains("broken_worktree"));
    assert!(tail.contains("broken_alternates"));
    assert!(tail.contains("\"total_issues\":2"));

    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn verification_recovers_without_new_session() {
    let root = temp_workspace("verify-recover-same-session");
    // State machine: 0 = Ready, 1 = Degraded, 2 = Ready (recovered).
    let phase = Arc::new(AtomicUsize::new(0));
    let phase_probe = phase.clone();
    let tools = ToolRegistry::new(&root, ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_state_probe(move || match phase_probe.load(Ordering::SeqCst) {
            0 => VerificationState::ready("diff-snap-1"),
            1 => VerificationState::degraded(
                Some("diff-partial".into()),
                vec![VerificationIssue::new(
                    VerificationIssueKind::BrokenWorktree,
                    Some(".scratch/broken".into()),
                    "missing gitdir",
                    true,
                )],
                1,
            ),
            _ => VerificationState::ready("diff-snap-2"),
        });

    let provider = ScriptedProvider::completions(vec![
        // Turn 1 (normal): answer
        Completion {
            reasoning: None,
            content: "Healthy workspace.".into(),
            tool_calls: Vec::new(),
            usage: None,
            finish_reason: Some("stop".into()),
        },
        // Turn 2 (degraded): tries edit -> blocked, then explains
        Completion {
            reasoning: None,
            content: "Trying edit".into(),
            tool_calls: vec![ToolCall {
                id: "tc-blocked".into(),
                name: "edit_file".into(),
                arguments: serde_json::json!({
                    "path": "README.md",
                    "old_string": "Original",
                    "new_string": "ShouldFail"
                })
                .to_string(),
            }],
            usage: None,
            finish_reason: Some("tool_calls".into()),
        },
        Completion {
            reasoning: None,
            content: "Blocked while degraded.".into(),
            tool_calls: Vec::new(),
            usage: None,
            finish_reason: Some("stop".into()),
        },
        // Turn 3 (recovered in SAME session): read + edit succeeds!
        Completion {
            reasoning: None,
            content: "Reading README".into(),
            tool_calls: vec![ToolCall {
                id: "tc-read".into(),
                name: "read_file".into(),
                arguments: serde_json::json!({"path":"README.md"}).to_string(),
            }],
            usage: None,
            finish_reason: Some("tool_calls".into()),
        },
        Completion {
            reasoning: None,
            content: "Editing README".into(),
            tool_calls: vec![ToolCall {
                id: "tc-edit-ok".into(),
                name: "edit_file".into(),
                arguments: serde_json::json!({
                    "path": "README.md",
                    "old_string": "Original",
                    "new_string": "Updated"
                })
                .to_string(),
            }],
            usage: None,
            finish_reason: Some("tool_calls".into()),
        },
        Completion {
            reasoning: None,
            content: "README updated after recovery.".into(),
            tool_calls: Vec::new(),
            usage: None,
            finish_reason: Some("stop".into()),
        },
    ]);

    let sink = CollectingSink::new();
    let agent = Agent::new(provider.clone(), tools, base_config()).with_event_sink(sink.clone());

    // Phase 0: normal
    let out1 = agent.run("你好").await.unwrap();
    assert_eq!(out1.stop_reason, AgentStopReason::Finished);
    assert!(sink.verification_events().is_empty());

    // Phase 1: broken -> degraded
    phase.store(1, Ordering::SeqCst);
    let out2 = agent
        .run_with_history_message(out1.messages, Message::user("帮我修改 README"))
        .await
        .unwrap();
    assert_eq!(out2.stop_reason, AgentStopReason::Finished);
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "# Original\n"
    );
    let events_after_degrade = sink.verification_events();
    assert_eq!(events_after_degrade.len(), 1);
    assert!(events_after_degrade[0].is_degraded_or_unavailable());

    // Phase 2: repaired -> recovered automatically in the SAME session!
    phase.store(2, Ordering::SeqCst);
    let out3 = agent
        .run_with_history_message(out2.messages, Message::user("现在继续修改 README"))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "# Updated\n",
        "recovered session must allow editing again"
    );
    assert!(out3.final_text.contains("updated"));
    let events_after_recover = sink.verification_events();
    assert_eq!(events_after_recover.len(), 2);
    assert!(events_after_recover[1].is_ready());

    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn degraded_snapshot_cannot_produce_verified_result() {
    let root = temp_workspace("degraded-no-verified-pass");
    let tools = ToolRegistry::new(&root, ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_state_probe(|| {
            VerificationState::degraded(
                Some("diff-partial-999".into()),
                vec![VerificationIssue::new(
                    VerificationIssueKind::ScanBudgetExceeded,
                    None,
                    "untracked entries exceeded scan limit",
                    true,
                )],
                1,
            )
        });
    tools.refresh_verification_state();
    tools.require_verifications(&["cargo test".into()]).unwrap();

    // Completion verification feedback MUST refuse verified completion while degraded.
    let feedback = tools.completion_verification_feedback(None);
    assert!(
        feedback.is_some(),
        "degraded snapshot must never satisfy completion verification"
    );
    let (status, ran) = tools.run_verification(None, 0);
    assert_ne!(status, RunVerification::Passed);
    assert_eq!(ran, 0);

    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn concurrent_sessions_isolate_degraded_and_healthy_permissions() {
    let broken_root = temp_workspace("concurrent-broken");
    let healthy_root = temp_workspace("concurrent-healthy");

    let broken_tools = ToolRegistry::new(&broken_root, ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_state_probe(|| {
            VerificationState::degraded(
                Some("diff-partial".into()),
                vec![VerificationIssue::new(
                    VerificationIssueKind::BrokenWorktree,
                    Some(".scratch/wt".into()),
                    "missing gitdir",
                    true,
                )],
                1,
            )
        });
    let healthy_tools = ToolRegistry::new(&healthy_root, ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_state_probe(|| VerificationState::ready("diff-healthy-1"));

    let broken_agent = Arc::new(Agent::new(
        ScriptedProvider::replies(&["broken reply", "broken reply 2"]),
        broken_tools,
        base_config(),
    ));
    let healthy_agent = Arc::new(Agent::new(
        ScriptedProvider::completions(vec![
            Completion {
                reasoning: None,
                content: "read".into(),
                tool_calls: vec![ToolCall {
                    id: "h-read".into(),
                    name: "read_file".into(),
                    arguments: serde_json::json!({"path":"README.md"}).to_string(),
                }],
                usage: None,
                finish_reason: Some("tool_calls".into()),
            },
            Completion {
                reasoning: None,
                content: "edit".into(),
                tool_calls: vec![ToolCall {
                    id: "h-edit".into(),
                    name: "edit_file".into(),
                    arguments: serde_json::json!({
                        "path":"README.md",
                        "old_string":"Original",
                        "new_string":"HealthyEdit"
                    })
                    .to_string(),
                }],
                usage: None,
                finish_reason: Some("tool_calls".into()),
            },
            Completion {
                reasoning: None,
                content: "edited".into(),
                tool_calls: Vec::new(),
                usage: None,
                finish_reason: Some("stop".into()),
            },
        ]),
        healthy_tools,
        base_config(),
    ));

    let (r1, r2, r3) = tokio::join!(
        broken_agent.run("question 1"),
        broken_agent.run("question 2"),
        healthy_agent.run("edit readme")
    );
    assert_eq!(r1.unwrap().stop_reason, AgentStopReason::Finished);
    assert_eq!(r2.unwrap().stop_reason, AgentStopReason::Finished);
    assert!(r3.is_ok());
    assert_eq!(
        std::fs::read_to_string(healthy_root.join("README.md")).unwrap(),
        "# HealthyEdit\n",
        "healthy session must not inherit degraded restriction from broken session"
    );
    assert_eq!(
        std::fs::read_to_string(broken_root.join("README.md")).unwrap(),
        "# Original\n"
    );

    std::fs::remove_dir_all(broken_root).unwrap();
    std::fs::remove_dir_all(healthy_root).unwrap();
}

#[tokio::test]
async fn degraded_verification_reports_reason_on_explicit_external_dispatch() {
    let root = temp_workspace("degraded-explicit-external");
    let provider = ScriptedProvider::replies(&["should not run"]);
    let tools = ToolRegistry::new(&root, ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_state_probe(|| {
            VerificationState::degraded(
                Some("diff-partial-ext".into()),
                vec![VerificationIssue::new(
                    VerificationIssueKind::ScanBudgetExceeded,
                    None,
                    "ancestor directory checks exceeded scan limit (2048)",
                    true,
                )],
                1,
            )
        });
    let catalog = SubagentCatalog::new(
        &root,
        crate::subagent::builtin_profiles(provider.clone()),
        Arc::new(crate::background::BackgroundTaskRegistry::default()),
    );
    let agent =
        Agent::new(provider.clone(), tools, base_config()).with_subagents(Arc::new(catalog));

    for prompt in ["你调用agy, 先来实现这个功能", "@agy inspect the repository"] {
        let err = agent
            .run(prompt)
            .await
            .expect_err("explicit external dispatch must be blocked while degraded");
        match err {
            AgentError::SubagentBlocked(message) => {
                assert!(
                    message.contains("workspace verification is degraded"),
                    "expected degraded verification message for {prompt:?}, got: {message}"
                );
                assert!(
                    message.contains("ancestor directory checks exceeded scan limit (2048)"),
                    "expected root verification diagnostic for {prompt:?}, got: {message}"
                );
                assert!(
                    message.contains("external executor dispatch (agy) is blocked"),
                    "expected blocked executor name for {prompt:?}, got: {message}"
                );
                assert!(
                    !message.contains("check worker availability"),
                    "must not mask degraded verification behind generic dispatch error: {message}"
                );
            }
            other => panic!("expected SubagentBlocked for {prompt:?}, got {other:?}"),
        }
    }
    assert!(provider.requests.lock().unwrap().is_empty());

    std::fs::remove_dir_all(root).unwrap();
}

struct RecordingAllowApprover {
    prompts: Mutex<Vec<String>>,
}

#[async_trait]
impl crate::tools::Approver for RecordingAllowApprover {
    async fn approve(
        &self,
        description: &str,
        always_allow_available: bool,
    ) -> crate::tools::ApprovalDecision {
        assert!(
            !always_allow_available,
            "temporary degraded-mode write override must never offer permanent always-allow"
        );
        self.prompts.lock().unwrap().push(description.to_owned());
        crate::tools::ApprovalDecision::AllowOnce
    }
}

#[tokio::test]
async fn temporary_write_override_requires_human_approval_and_keeps_verification_disabled() {
    let root = temp_workspace("temp-write-override");

    // 1. Even in FullAccess, default DenyApprover must block request_temporary_write.
    let denied_tools = ToolRegistry::new(&root, ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_state_probe(|| {
            VerificationState::degraded(
                Some("diff-partial-1".into()),
                vec![VerificationIssue::new(
                    VerificationIssueKind::BrokenWorktree,
                    Some(".scratch/wt".into()),
                    "missing gitdir",
                    true,
                )],
                1,
            )
        });
    denied_tools.refresh_verification_state();
    let deny_err = denied_tools
        .execute(&ToolCall {
            id: "req-deny".into(),
            name: "workspace_verification_status".into(),
            arguments: serde_json::json!({
                "request_temporary_write": true,
                "reason": "delete stale worktree"
            })
            .to_string(),
        })
        .await
        .expect_err("non-interactive approver must deny temporary write unlock");
    assert!(
        matches!(deny_err, ToolError::ApprovalDenied(_)),
        "expected ApprovalDenied, got {deny_err:?}"
    );
    assert!(!denied_tools.is_verification_write_override_active());
    assert!(denied_tools.is_verification_write_blocked());

    // 2. ReadOnly workspace policy and delegation_read_only can never be bypassed.
    let approver = Arc::new(RecordingAllowApprover {
        prompts: Mutex::new(Vec::new()),
    });
    let ro_tools = ToolRegistry::new(&root, ApprovalMode::ReadOnly)
        .unwrap()
        .with_approver(approver.clone())
        .with_verification_state_probe(|| {
            VerificationState::degraded(
                None,
                vec![VerificationIssue::new(
                    VerificationIssueKind::BrokenWorktree,
                    Some(".scratch/wt".into()),
                    "missing gitdir",
                    true,
                )],
                1,
            )
        });
    ro_tools.refresh_verification_state();
    let ro_err = ro_tools
        .execute(&ToolCall {
            id: "req-ro".into(),
            name: "workspace_verification_status".into(),
            arguments: serde_json::json!({"request_temporary_write": true}).to_string(),
        })
        .await
        .expect_err("ReadOnly approval mode must refuse temporary write unlock");
    assert!(
        matches!(ro_err, ToolError::ReadOnlyPolicy(_)),
        "expected ReadOnlyPolicy, got {ro_err:?}"
    );
    assert!(approver.prompts.lock().unwrap().is_empty());

    // 3. Interactive approval unlocks writes for this session, while keeping can_verify=false.
    let tools = ToolRegistry::new(&root, ApprovalMode::FullAccess)
        .unwrap()
        .with_approver(approver.clone())
        .with_verification_state_probe(|| {
            VerificationState::degraded(
                Some("diff-partial-2".into()),
                vec![VerificationIssue::new(
                    VerificationIssueKind::BrokenWorktree,
                    Some(".scratch/wt".into()),
                    "missing gitdir",
                    true,
                )],
                1,
            )
        });
    tools.refresh_verification_state();
    tools.require_verifications(&["cargo test".into()]).unwrap();

    let unlocked = tools
        .execute(&ToolCall {
            id: "req-allow".into(),
            name: "workspace_verification_status".into(),
            arguments: serde_json::json!({
                "request_temporary_write": true,
                "reason": "clean up broken .scratch/wt"
            })
            .to_string(),
        })
        .await
        .expect("interactive approval must unlock temporary writes");
    assert!(tools.is_verification_write_override_active());
    assert!(!tools.is_verification_write_blocked());
    let parsed: serde_json::Value = serde_json::from_str(&unlocked.text).unwrap();
    assert_eq!(parsed["workspace_verification"]["can_write"], true);
    assert_eq!(
        parsed["workspace_verification"]["temporary_write_override"],
        true
    );
    assert_eq!(parsed["workspace_verification"]["can_verify"], false);
    assert_eq!(approver.prompts.lock().unwrap().len(), 1);
    assert!(
        approver.prompts.lock().unwrap()[0].contains("clean up broken .scratch/wt"),
        "approval prompt must show user-requested reason"
    );

    // Edits now succeed while degraded verification remains unverified.
    tools
        .execute(&ToolCall {
            id: "read-1".into(),
            name: "read_file".into(),
            arguments: serde_json::json!({"path": "README.md"}).to_string(),
        })
        .await
        .unwrap();
    tools
        .execute(&ToolCall {
            id: "edit-1".into(),
            name: "edit_file".into(),
            arguments: serde_json::json!({
                "path": "README.md",
                "old_string": "Original",
                "new_string": "Cleaned"
            })
            .to_string(),
        })
        .await
        .expect("edit_file must succeed after user-approved temporary write unlock");
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "# Cleaned\n"
    );
    assert!(
        tools.completion_verification_feedback(None).is_some(),
        "verified completion must stay disabled while Git verification is degraded"
    );
    let (status, _) = tools.run_verification(None, 0);
    assert_ne!(status, RunVerification::Passed);

    // 4. Revoking returns immediately to read-only degraded mode.
    tools
        .execute(&ToolCall {
            id: "req-revoke".into(),
            name: "workspace_verification_status".into(),
            arguments: serde_json::json!({"revoke_temporary_write": true}).to_string(),
        })
        .await
        .unwrap();
    assert!(!tools.is_verification_write_override_active());
    assert!(tools.is_verification_write_blocked());
    let blocked_after_revoke = tools
        .execute(&ToolCall {
            id: "edit-2".into(),
            name: "edit_file".into(),
            arguments: serde_json::json!({
                "path": "README.md",
                "old_string": "Cleaned",
                "new_string": "Blocked"
            })
            .to_string(),
        })
        .await
        .expect_err("edit_file must be blocked again after revoke");
    assert!(matches!(
        blocked_after_revoke,
        ToolError::VerificationDegraded { .. }
    ));

    std::fs::remove_dir_all(root).unwrap();
}
