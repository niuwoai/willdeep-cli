use crate::types::ToolCall;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

const REPEATED_FAILURE_LIMIT: usize = 3;

#[derive(Default)]
pub(super) struct BlockedToolTracker {
    blocked: Option<(String, usize)>,
}

// A new UI label does not make a command a new attempt or new evidence.
// Keep all execution options, including cwd, timeout, and network access.
fn execution_arguments(call: &ToolCall) -> String {
    let Ok(mut args) = call.parsed_arguments() else {
        return call.arguments.clone();
    };
    if call.name == "run_command"
        && let Some(fields) = args.as_object_mut()
    {
        fields.remove("label");
    }
    args.to_string()
}

impl BlockedToolTracker {
    fn key(call: &ToolCall) -> String {
        format!("{}:{}", call.name, execution_arguments(call))
    }

    /// A missing pytest module fails before any selector can run. Group only
    /// that proven failure, retaining the interpreter and cwd as part of the key.
    fn missing_pytest_key(call: &ToolCall) -> Option<String> {
        if call.name != "run_command" {
            return None;
        }
        let arguments = call.parsed_arguments().ok()?;
        let command = arguments.get("command")?.as_str()?;
        let interpreter = crate::ToolRegistry::missing_pytest_interpreter(command)?;
        let cwd = arguments
            .get("cwd")
            .and_then(|cwd| cwd.as_str())
            .unwrap_or("");
        // Remove lexical `.` components without resolving symlinks or treating
        // distinct parent traversals as equivalent.
        let cwd = Path::new(cwd)
            .components()
            .filter(|component| !matches!(component, Component::CurDir))
            .collect::<PathBuf>();
        Some(format!("missing-pytest:{}:{interpreter}", cwd.display()))
    }

    pub fn refuses(&self, call: &ToolCall) -> bool {
        self.blocked.as_ref().is_some_and(|(key, count)| {
            *count >= REPEATED_FAILURE_LIMIT
                && if key.starts_with("missing-pytest:") {
                    Self::missing_pytest_key(call).as_ref() == Some(key)
                } else {
                    *key == Self::key(call)
                }
        })
    }

    pub fn observe(&mut self, call: &ToolCall, output: &str, is_error: bool, novel_progress: bool) {
        // A rejected call was not executed. Preserve the failure group it hit;
        // otherwise its HookDenied output replaces a missing-pytest group.
        if is_error && self.refuses(call) {
            return;
        }
        // New search results do not repair a deterministic command failure.
        // Only a successful write or command can change the relevant state.
        if novel_progress
            && !is_error
            && (matches!(call.name.as_str(), "create_file" | "edit_file")
                || (call.name == "run_command" && output.starts_with("exit_code: 0\n")))
        {
            self.blocked = None;
            return;
        }
        let failed = is_error
            || (call.name == "run_command"
                && output.starts_with("exit_code:")
                && !output.starts_with("exit_code: 0\n"));
        if !failed {
            return;
        }
        let missing_pytest = Self::missing_pytest_key(call).filter(|_| {
            let command = call
                .parsed_arguments()
                .ok()
                .and_then(|args| args.get("command")?.as_str().map(str::to_owned));
            command.is_some_and(|command| {
                crate::ToolRegistry::is_verification_invocation_error(&command, Some(1), output)
            })
        });
        let key = missing_pytest.unwrap_or_else(|| Self::key(call));
        match &mut self.blocked {
            Some((previous, count)) if *previous == key => *count = count.saturating_add(1),
            _ => self.blocked = Some((key, 1)),
        }
    }
}

/// Novel successful observations are evidence; another attempt at the same error is not.
#[derive(Default)]
pub(super) struct ProgressTracker {
    seen: HashSet<[u8; 32]>,
}

impl ProgressTracker {
    pub fn observe(&mut self, call: &ToolCall, output: &str, is_error: bool) -> bool {
        if is_error {
            return false;
        }
        if call.name == "run_command"
            && output.starts_with("exit_code:")
            && !output.starts_with("exit_code: 0\n")
        {
            return false;
        }
        let arguments = execution_arguments(call);
        let mut hash = Sha256::new();
        for part in [call.name.as_str(), arguments.as_str(), output] {
            hash.update(part.as_bytes());
            hash.update([0]);
        }
        self.seen.insert(hash.finalize().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{Agent, AgentConfig, AgentEvent, EventSink};
    use crate::goal::{ContinuationRung, GoalBudget, GoalContinuation};
    use crate::provider::{Provider, ProviderError};
    use crate::types::{Completion, Message, ToolDefinition};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    struct FailingCommandProvider;

    struct WriteThenWaitProvider(std::sync::atomic::AtomicUsize);

    struct TestOnlyFixProvider(std::sync::atomic::AtomicUsize);
    #[async_trait::async_trait]
    impl Provider for TestOnlyFixProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            let calls = if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                vec![ToolCall { id: "test-only".into(), name: "edit_file".into(), arguments: serde_json::json!({"path":"tests/check.rs", "old_string":"original test", "new_string":"weakened test", "expected_version": format!("sha256:{:x}", <sha2::Sha256 as sha2::Digest>::digest(b"original test"))}).to_string() }]
            } else {
                Vec::new()
            };
            Ok(Completion {
                reasoning: None,
                content: "Finished the fix".into(),
                tool_calls: calls,
                finish_reason: Some("stop".into()),
                usage: None,
            })
        }
    }

    #[tokio::test]
    async fn test_only_change_cannot_finish_an_implementation_contract() {
        let root =
            std::env::temp_dir().join(format!("implementation-contract-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("tests/check.rs"), "original test").unwrap();
        std::fs::write(root.join("src/fix.rs"), "unchanged implementation").unwrap();
        let tools = crate::ToolRegistry::new(&root, crate::ApprovalMode::FullAccess)
            .unwrap()
            .with_completion_contract(crate::tools::CompletionContract {
                require_changed_globs: vec!["src/**".into()],
                preserve_existing_globs: vec!["tests/**".into()],
            })
            .unwrap();
        let agent = Agent::new(
            Arc::new(TestOnlyFixProvider(0.into())),
            tools,
            AgentConfig {
                max_turns: 5,
                system_prompt: "test".into(),
                context_window: 128_000,
                token_budget: None,
            },
        );
        let outcome = agent
            .run("Fix production code without changing existing tests")
            .await
            .unwrap();
        assert_eq!(
            outcome.stop_reason,
            crate::agent::AgentStopReason::Unverified
        );
        assert!(
            outcome
                .messages
                .iter()
                .any(|m| m.content.contains("Existing files protected"))
        );
        assert_eq!(
            std::fs::read_to_string(root.join("src/fix.rs")).unwrap(),
            "unchanged implementation"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[async_trait::async_trait]
    impl Provider for WriteThenWaitProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
                std::future::pending::<()>().await;
            }
            Ok(Completion {
                reasoning: None,
                content: "implementing".into(),
                tool_calls: vec![ToolCall {
                    id: "write".into(),
                    name: "create_file".into(),
                    arguments: r#"{"path":"fix.rs","content":"retained fix"}"#.into(),
                }],
                finish_reason: Some("tool_calls".into()),
                usage: None,
            })
        }
    }

    #[tokio::test]
    async fn time_budget_retains_completed_write_and_returns_partial_history() {
        let root = std::env::temp_dir().join(format!("time-budget-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let agent = Agent::new(
            Arc::new(WriteThenWaitProvider(0.into())),
            crate::ToolRegistry::new(&root, crate::ApprovalMode::FullAccess).unwrap(),
            AgentConfig {
                max_turns: 6,
                system_prompt: "test".into(),
                context_window: 128_000,
                token_budget: None,
            },
        )
        .with_time_budget(Duration::from_millis(250));
        let outcome =
            tokio::time::timeout(Duration::from_secs(5), agent.run("Fix the implementation"))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            outcome.stop_reason,
            crate::agent::AgentStopReason::BudgetLimited
        );
        assert_eq!(
            std::fs::read_to_string(root.join("fix.rs")).unwrap(),
            "retained fix"
        );
        assert!(
            outcome
                .messages
                .iter()
                .any(|m| m.tool_call_id.as_deref() == Some("write"))
        );
        assert!(!outcome.stop_reason.is_complete());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[async_trait::async_trait]
    impl Provider for FailingCommandProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            Ok(Completion {
                reasoning: None,
                content: "retry".into(),
                tool_calls: vec![ToolCall {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: "run_command".into(),
                    arguments: r#"{"command":"false"}"#.into(),
                }],
                finish_reason: Some("tool_calls".into()),
                usage: None,
            })
        }
    }

    #[tokio::test]
    async fn ordinary_agent_does_not_execute_unchanged_failures_forever() {
        let root = std::env::temp_dir().join(format!("blocked-loop-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let agent = Agent::new(
            Arc::new(FailingCommandProvider),
            crate::ToolRegistry::new(&root, crate::ApprovalMode::FullAccess).unwrap(),
            AgentConfig {
                max_turns: 6,
                system_prompt: "test".into(),
                context_window: 128_000,
                token_budget: None,
            },
        );
        let outcome = agent.run("Diagnose failures").await.unwrap();
        let outputs = outcome
            .messages
            .iter()
            .filter(|m| m.role == crate::types::Role::Tool)
            .collect::<Vec<_>>();
        assert_eq!(
            outputs
                .iter()
                .filter(|m| m.content.starts_with("exit_code: 1\n"))
                .count(),
            3
        );
        assert_eq!(
            outputs
                .iter()
                .filter(|m| m.content.contains("It was not executed again"))
                .count(),
            3
        );
        assert!(!outcome.stop_reason.is_complete());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repeated_failed_action_requires_new_successful_evidence_before_retry() {
        let call = ToolCall {
            id: "one".into(),
            name: "run_command".into(),
            arguments: r#"{"command":"pytest"}"#.into(),
        };
        let mut tracker = BlockedToolTracker::default();
        for _ in 0..3 {
            tracker.observe(&call, "approval denied", true, false);
        }
        assert!(tracker.refuses(&call));
        let mut repeated = call.clone();
        repeated.id = "new-id".into();
        assert!(tracker.refuses(&repeated));
        tracker.observe(&call, "unchanged read", false, false);
        assert!(tracker.refuses(&call));
        let fix = ToolCall {
            id: "fix".into(),
            name: "edit_file".into(),
            arguments: r#"{"path":"src/fix.py"}"#.into(),
        };
        tracker.observe(&fix, "applied fix", false, true);
        assert!(!tracker.refuses(&call));
        for _ in 0..3 {
            tracker.observe(&call, "exit_code: 1\nassertion failed", false, false);
        }
        assert!(tracker.refuses(&call));
    }

    #[test]
    fn relabeling_a_command_neither_resets_retries_nor_creates_progress() {
        let check = |label: &str, cwd: &str, timeout: u64| ToolCall {
            id: label.into(),
            name: "run_command".into(),
            arguments: serde_json::json!({
                "command": "cargo test", "label": label, "cwd": cwd, "timeout_seconds": timeout
            })
            .to_string(),
        };
        let mut blocked = BlockedToolTracker::default();
        for label in ["test", "retest", "try again"] {
            blocked.observe(&check(label, "app", 30), "exit_code: 1\n", false, false);
        }
        let retry = check("verify", "app", 30);
        assert!(blocked.refuses(&retry));
        assert!(!blocked.refuses(&check("verify", "lib", 30)));
        assert!(!blocked.refuses(&check("verify", "app", 60)));
        blocked.observe(
            &ToolCall {
                id: "fix".into(),
                name: "edit_file".into(),
                arguments: "{}".into(),
            },
            "edited",
            false,
            true,
        );
        assert!(!blocked.refuses(&retry));

        let mut progress = ProgressTracker::default();
        assert!(progress.observe(&retry, "exit_code: 0\n", false));
        assert!(!progress.observe(&check("final", "app", 30), "exit_code: 0\n", false));
    }

    #[test]
    fn missing_pytest_retries_cannot_evade_block_by_changing_selectors() {
        let mut tracker = BlockedToolTracker::default();
        for selector in ["one.py", "two.py", "three.py"] {
            let call = ToolCall {
                id: selector.into(),
                name: "run_command".into(),
                arguments: serde_json::json!({
                    "command": format!("python -m pytest {selector}"),
                    "cwd": "/project",
                    "timeout_seconds": 60
                })
                .to_string(),
            };
            tracker.observe(
                &call,
                "exit_code: 1\nstdout:\n\nstderr:\npython: No module named pytest\n",
                false,
                false,
            );
        }
        let same_environment = ToolCall {
            id: "new".into(),
            name: "run_command".into(),
            arguments: serde_json::json!({
                "command": "python -m pytest four.py",
                "cwd": "/project",
                "timeout_seconds": 120
            })
            .to_string(),
        };
        assert!(tracker.refuses(&same_environment));
        tracker.observe(
            &same_environment,
            "tool error: This unchanged action failed three times. It was not executed again.",
            true,
            false,
        );
        let fifth_selector = ToolCall {
            arguments: r#"{"command":"python -m pytest five.py","cwd":"/project"}"#.into(),
            ..same_environment.clone()
        };
        assert!(tracker.refuses(&fifth_selector));
        let other_cwd = ToolCall {
            arguments: serde_json::json!({
                "command": "python -m pytest four.py", "cwd": "/other"
            })
            .to_string(),
            ..same_environment.clone()
        };
        assert!(!tracker.refuses(&other_cwd));
        let other_interpreter = ToolCall {
            arguments: serde_json::json!({
                "command": "python3 -m pytest four.py", "cwd": "/project"
            })
            .to_string(),
            ..same_environment.clone()
        };
        assert!(!tracker.refuses(&other_interpreter));
        let read = ToolCall {
            id: "read".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"README.md"}"#.into(),
        };
        tracker.observe(&read, "new read", false, true);
        assert!(tracker.refuses(&same_environment));
        for name in [
            "grep_files",
            "search_files",
            "list_directory",
            "read_tool_output",
        ] {
            tracker.observe(
                &ToolCall {
                    name: name.into(),
                    ..read.clone()
                },
                "new results",
                false,
                true,
            );
            assert!(
                tracker.refuses(&same_environment),
                "{name} must not clear the block"
            );
        }
        tracker.observe(&same_environment, "exit_code: 0\n1 passed", false, true);
        assert!(!tracker.refuses(&same_environment));
    }

    #[test]
    fn missing_pytest_groups_virtualenv_interpreter_and_default_cwd() {
        let call = |command: &str, cwd: Option<&str>| ToolCall {
            id: "test".into(),
            name: "run_command".into(),
            arguments: serde_json::json!({"command": command, "cwd": cwd}).to_string(),
        };
        let mut tracker = BlockedToolTracker::default();
        let output = "exit_code: 1\nstdout:\n\nstderr:\n.venv/bin/python: No module named pytest\n";
        for selector in ["one.py", "two.py", "three.py"] {
            tracker.observe(
                &call(&format!(".venv/bin/python -m pytest {selector}"), None),
                output,
                false,
                false,
            );
        }
        assert!(tracker.refuses(&call(".venv/bin/python -m pytest four.py", Some("."))));
        assert!(tracker.refuses(&call(".venv/bin/python -m pytest four.py", Some("./"))));
        assert!(!tracker.refuses(&call("other/bin/python -m pytest four.py", None)));

        let mut nested = BlockedToolTracker::default();
        for selector in ["one.py", "two.py", "three.py"] {
            nested.observe(
                &call(
                    &format!(".venv/bin/python -m pytest {selector}"),
                    Some("child"),
                ),
                output,
                false,
                false,
            );
        }
        assert!(nested.refuses(&call(".venv/bin/python -m pytest four.py", Some("child/."))));
        assert!(!nested.refuses(&call(".venv/bin/python -m pytest four.py", Some("other"))));
    }

    #[test]
    fn quoted_pytest_selectors_share_missing_module_block() {
        let mut tracker = BlockedToolTracker::default();
        for selector in ["one", "two", "three"] {
            let call = ToolCall {
                id: selector.into(),
                name: "run_command".into(),
                arguments: serde_json::json!({
                    "command": format!("python -m pytest 'tests/{selector} case.py'")
                })
                .to_string(),
            };
            tracker.observe(
                &call,
                "exit_code: 1\nstdout:\n\nstderr:\npython: No module named pytest\n",
                false,
                false,
            );
        }
        let next = ToolCall {
            id: "next".into(),
            name: "run_command".into(),
            arguments: r#"{"command":"python -m pytest 'tests/four case.py'"}"#.into(),
        };
        assert!(tracker.refuses(&next));
    }

    #[test]
    fn missing_pytest_goal_receipts_still_block_new_selectors() {
        let mut tracker = BlockedToolTracker::default();
        for selector in ["one.py", "two.py", "three.py"] {
            let command = format!("python -m pytest {selector}");
            let call = ToolCall {
                id: selector.into(),
                name: "run_command".into(),
                arguments: serde_json::json!({"command": command}).to_string(),
            };
            let output = format!(
                "exit_code: 1\nstdout:\n\nstderr:\npython: No module named pytest\n[goal-evidence] {}",
                serde_json::json!({"command": command, "exit_code": 1, "status": "failed"})
            );
            tracker.observe(&call, &output, false, false);
        }
        let next = ToolCall {
            id: "four".into(),
            name: "run_command".into(),
            arguments: r#"{"command":"python -m pytest four.py"}"#.into(),
        };
        assert!(tracker.refuses(&next));
    }

    struct RepeatingProvider {
        request: std::sync::atomic::AtomicUsize,
        path: &'static str,
    }

    #[async_trait::async_trait]
    impl Provider for RepeatingProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            let request = self
                .request
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Completion {
                reasoning: None,
                content: "Work remains outstanding".into(),
                tool_calls: if request.is_multiple_of(2) {
                    vec![ToolCall {
                        id: format!("attempt-{request}"),
                        name: "read_file".into(),
                        arguments: serde_json::json!({"path": self.path}).to_string(),
                    }]
                } else {
                    Vec::new()
                },
                finish_reason: Some("stop".into()),
                usage: None,
            })
        }
    }

    #[derive(Default)]
    struct ProgressEvents(Mutex<Vec<(tokio::time::Instant, AgentEvent)>>);

    #[async_trait::async_trait]
    impl EventSink for ProgressEvents {
        async fn emit(&self, event: AgentEvent) {
            self.0
                .lock()
                .unwrap()
                .push((tokio::time::Instant::now(), event));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn actual_goal_loop_escalates_repeated_errors_and_unchanged_successes() {
        for (path, is_error, reconcile_index) in
            [("missing.txt", true, 2), ("stable.txt", false, 3)]
        {
            let root = std::env::temp_dir().join(format!("progress-loop-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("stable.txt"), "unchanged evidence").unwrap();
            let goal = Arc::new(GoalContinuation::new());
            goal.activate(
                "Complete the outstanding task",
                GoalBudget {
                    wall_clock: None,
                    max_continuations: 20,
                    max_tokens: None,
                },
            );
            let events = Arc::new(ProgressEvents::default());
            let provider = Arc::new(RepeatingProvider {
                request: 0.into(),
                path,
            });
            let agent = Agent::new(
                provider,
                crate::ToolRegistry::new(&root, crate::ApprovalMode::ReadOnly).unwrap(),
                AgentConfig {
                    max_turns: 12,
                    system_prompt: "test".into(),
                    context_window: 128_000,
                    token_budget: None,
                },
            )
            .with_goal_continuation(goal)
            .with_event_sink(events.clone());
            // With no wall-clock budget or competing timers, Tokio only advances
            // virtual time for backoff sleeps; real file I/O still runs to completion.
            let started = tokio::time::Instant::now();
            let outcome = agent.run("Continue working").await.unwrap();
            let elapsed = started.elapsed();
            assert!(!outcome.stop_reason.is_complete());
            let events = events.0.lock().unwrap();
            let calls: Vec<_> = events
                .iter()
                .filter_map(|(_, event)| {
                    if let AgentEvent::ToolCompleted { is_error, .. } = event {
                        Some(*is_error)
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(
                calls,
                vec![is_error; 6],
                "actual tool executions must match the scenario"
            );
            let rungs: Vec<_> = events
                .iter()
                .filter_map(|(_, event)| {
                    if let AgentEvent::GoalContinuationInjected { rung } = event {
                        Some(*rung)
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(rungs.len(), 6);
            assert_eq!(rungs[0], ContinuationRung::Guidance);
            assert_eq!(rungs[reconcile_index], ContinuationRung::Reconcile);
            assert_eq!(rungs[5], ContinuationRung::Backoff);
            let injection_times: Vec<_> = events
                .iter()
                .filter_map(|(at, event)| {
                    matches!(event, AgentEvent::GoalContinuationInjected { .. })
                        .then_some(at.duration_since(started))
                })
                .collect();
            let mut expected_times = vec![Duration::ZERO; 6];
            if is_error {
                expected_times[5] = Duration::from_secs(60);
            }
            assert_eq!(
                injection_times, expected_times,
                "{path}: only the first backoff may delay the next continuation"
            );
            assert_eq!(
                elapsed - injection_times[5],
                Duration::from_secs(if is_error { 300 } else { 60 }),
                "{path}: the final continuation must wait its full backoff before returning"
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn errors_and_repeated_successes_do_not_count_as_progress() {
        let mut tracker = ProgressTracker::default();
        let call = ToolCall {
            id: "first".to_owned(),
            name: "read_file".to_owned(),
            arguments: r#"{"path":"a"}"#.to_owned(),
        };
        assert!(!tracker.observe(&call, "not found", true));
        assert!(tracker.observe(&call, "content", false));
        assert!(!tracker.observe(
            &ToolCall {
                id: "second".to_owned(),
                ..call.clone()
            },
            "content",
            false
        ));
        assert!(tracker.observe(&call, "changed content", false));
        let command = ToolCall {
            name: "run_command".to_owned(),
            ..call
        };
        assert!(!tracker.observe(&command, "exit_code: 1\nstdout:\n", false));
        assert!(tracker.observe(&command, "exit_code: 0\nstdout:\n", false));
    }
}
