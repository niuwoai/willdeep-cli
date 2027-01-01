use super::*;
use crate::types::Role;
use std::collections::BTreeSet;

pub(super) const UNKNOWN_RESULT: &str = "[willdeep-unknown-tool-effect]";

pub(crate) fn has_unknown_effect(messages: &[Message]) -> bool {
    messages
        .iter()
        .any(|message| message.role == Role::Tool && message.content.starts_with(UNKNOWN_RESULT))
}

fn key(call: &ToolCall) -> String {
    // Both MCP entry points can dispatch the same operation. Flatten the
    // wrapper before comparing receipts, without interpreting plugin arguments.
    if call.name == "call_mcp_tool"
        && let Ok(wrapped) = call.parsed_arguments()
        && let Some(name) = wrapped.get("name").and_then(|n| n.as_str())
        && name.starts_with("mcp__")
        && let Some(mut args) = wrapped.get("arguments").cloned()
    {
        args.sort_all_objects();
        return serde_json::json!([name, args.to_string()]).to_string();
    }
    if call.name == "run_command"
        && let Some(key) = ToolRegistry::command_effect_key(call)
    {
        return key;
    }
    let arguments = serde_json::from_str::<serde_json::Value>(&call.arguments)
        .map(|mut value| {
            // The same worker can repeat file writes or commands regardless
            // of whether the parent waits. Include old implicit foreground
            // calls when protecting an unknown dispatch against replay.
            if let Some(arguments) = value.as_object_mut() {
                match call.name.as_str() {
                    "spawn_agent" | "monitor" => {
                        arguments.remove("run_in_background");
                        arguments.remove("label");
                        if call.name != "spawn_agent" {
                            arguments.remove("timeout_seconds");
                        }
                    }
                    "web_fetch" => {
                        if let Some(method) = arguments.get_mut("method")
                            && let Some(text) = method.as_str()
                        {
                            *method = text.trim().to_ascii_uppercase().into();
                        }
                        arguments.remove("max_chars");
                    }
                    _ => {}
                }
            }
            value.sort_all_objects();
            value.to_string()
        })
        .unwrap_or_else(|_| call.arguments.clone());
    serde_json::json!([call.name, arguments]).to_string()
}

pub(super) struct UncertainCalls(BTreeSet<String>);

impl UncertainCalls {
    /// Preserve missing results as UNKNOWN, not as success or permission to retry.
    /// This also retains the original call arguments through protocol sanitation.
    pub(super) fn recover(messages: &mut Vec<Message>) -> Self {
        let original = std::mem::take(messages);
        let mut uncertain = BTreeSet::new();
        let mut index = 0;
        while index < original.len() {
            let message = &original[index];
            messages.push(message.clone());
            index += 1;
            if message.role != Role::Assistant || message.tool_calls.is_empty() {
                continue;
            }
            let start = index;
            while index < original.len() && original[index].role == Role::Tool {
                messages.push(original[index].clone());
                index += 1;
            }
            for call in &message.tool_calls {
                let result = original[start..index]
                    .iter()
                    .find(|result| result.tool_call_id.as_deref() == Some(&call.id));
                if result.is_none_or(|result| result.content.starts_with(UNKNOWN_RESULT)) {
                    uncertain.insert(key(call));
                    if result.is_none() {
                        messages.push(Message::tool(call, format!("{UNKNOWN_RESULT} The previous execution has no saved result. Its effects are unknown. Inspect current state before deciding whether to retry; this is not a success receipt. Repeating the same side-effecting call requires explicit one-time approval.")));
                    }
                }
            }
        }
        Self(uncertain)
    }

    // A transport error may arrive after a write was accepted. Keep it in
    // the current turn's guard as well as the durable tool-result history.
    pub(super) fn error_output(&mut self, call: &ToolCall, error: &ToolError) -> String {
        use crate::mcp::McpError;
        let uncertain = match error {
            ToolError::PostOutcomeUnknown(_) => true,
            ToolError::Mcp(error) => matches!(
                error,
                McpError::Timeout(_)
                    | McpError::Exited(_)
                    | McpError::Transport(_)
                    | McpError::Io(_)
                    | McpError::Json(_)
                    | McpError::Http {
                        status: 408 | 500..=599,
                        ..
                    }
            ),
            _ => false,
        };
        if uncertain {
            self.0.insert(key(call));
            format!(
                "{UNKNOWN_RESULT} tool error: {error}. Check remote state before retrying. The action may already have succeeded."
            )
        } else {
            format!("tool error: {error}")
        }
    }

    pub(super) fn needs_approval(&self, call: &ToolCall) -> bool {
        effect_key(call).is_some_and(|key| self.0.contains(&key))
    }
}

/// Compare actions independently of provider-assigned IDs. Use the same
/// semantics for unresolved receipts and for completed steps after a retry.
pub(super) fn effect_key(call: &ToolCall) -> Option<String> {
    let post = call.name == "web_fetch"
        && call.parsed_arguments().ok().is_some_and(|args| {
            args.get("method")
                .and_then(|m| m.as_str())
                .is_some_and(|m| m.trim().eq_ignore_ascii_case("POST"))
        });
    (post
        || call.name.starts_with("plugin__")
        || call.name.starts_with("mcp__")
        || matches!(
            call.name.as_str(),
            "run_command"
                | "monitor"
                | "create_file"
                | "edit_file"
                | "file_changes"
                | "lsp"
                | "ast_grep"
                | "browser"
                | "create_worktree"
                | "call_mcp_tool"
                | "configuration_write"
                | "plugin_settings_write"
                | "board_post"
                | "spawn_agent"
                | "send_session_message"
                | "start_session"
                | "continue_session"
                | "retry_session_task"
                | "workflow_control"
                | "schedule_task"
                | "manage_scheduled_task"
                | "complete_scheduled_task"
                | "agent_library_manage"
                | "send_agent_message"
                | "stop_agent"
                | "kill_job"
        ))
    .then(|| key(call))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Completion, ToolDefinition};
    use crate::{ApprovalDecision, ApprovalMode, Approver};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "create_file".into(),
            arguments: r#"{"path":"result.txt","content":"once"}"#.into(),
        }
    }

    #[test]
    fn missing_receipt_preserves_arguments_and_survives_repeated_recovery() {
        let mut history = vec![Message::assistant("working", vec![call("old")])];
        let calls = UncertainCalls::recover(&mut history);
        sanitize_tool_history(&mut history);
        assert_eq!(history[0].tool_calls.len(), 1);
        assert!(history[1].content.starts_with(UNKNOWN_RESULT));
        assert!(calls.needs_approval(&call("new")));
        let again = UncertainCalls::recover(&mut history);
        assert_eq!(history.len(), 2);
        let mut reordered = call("different-id");
        reordered.arguments = r#"{ "content": "once", "path": "result.txt" }"#.into();
        assert!(again.needs_approval(&reordered));
    }

    #[test]
    fn interrupted_spawn_still_needs_approval_when_the_wait_mode_changes() {
        let original = ToolCall {
            id: "old-implicit-foreground".into(),
            name: "spawn_agent".into(),
            arguments: json!({"profile":"scout","prompt":"inspect"}).to_string(),
        };
        let mut history = vec![Message::assistant("Delegating", vec![original.clone()])];
        let uncertain = UncertainCalls::recover(&mut history);
        assert_eq!(history[0].tool_calls[0].arguments, original.arguments);
        for mode in [json!(true), json!(false), json!(null)] {
            let changed_mode = ToolCall {
                arguments: json!({"profile":"scout","prompt":"inspect","run_in_background":mode})
                    .to_string(),
                ..original.clone()
            };
            assert!(uncertain.needs_approval(&changed_mode));
        }
        assert!(!uncertain.needs_approval(&ToolCall {
            arguments: json!({"profile":"scout","prompt":"unrelated"}).to_string(),
            ..original
        }));
    }

    #[test]
    fn interrupted_external_effects_require_review_even_after_display_changes() {
        for (name, before, after, expected) in [
            (
                "run_command",
                json!({"command":"publish"}),
                json!({"command":"publish","timeout_seconds":5,"label":"retry","run_in_background":true}),
                true,
            ),
            ("plugin__demo__post", json!({"a":1}), json!({"a":1}), true),
            ("mcp__demo__post", json!({}), json!({}), true),
            (
                "web_fetch",
                json!({"url":"https://example.com","method":"post"}),
                json!({"url":"https://example.com","method":"POST"}),
                true,
            ),
            (
                "web_fetch",
                json!({"method":"GET"}),
                json!({"method":"GET"}),
                false,
            ),
            (
                "send_session_message",
                json!({"session_id":"one"}),
                json!({"session_id":"two"}),
                false,
            ),
        ] {
            let original = ToolCall {
                id: "old".into(),
                name: name.into(),
                arguments: before.to_string(),
            };
            let mut history = vec![Message::assistant("working", vec![original.clone()])];
            let calls = UncertainCalls::recover(&mut history);
            assert_eq!(
                calls.needs_approval(&ToolCall {
                    arguments: after.to_string(),
                    ..original
                }),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn interrupted_mcp_cannot_change_entry_points_to_escape_review() {
        let direct = ToolCall {
            id: "a".into(),
            name: "mcp__demo__send".into(),
            arguments: r#"{"to":"Ada"}"#.into(),
        };
        let wrapped = ToolCall {
            id: "b".into(),
            name: "call_mcp_tool".into(),
            arguments: json!({"name": direct.name, "arguments":{"to":"Ada"}}).to_string(),
        };
        for (old, new) in [(&direct, &wrapped), (&wrapped, &direct)] {
            let mut history = vec![Message::assistant("working", vec![old.clone()])];
            assert!(UncertainCalls::recover(&mut history).needs_approval(new));
        }
    }

    #[test]
    fn transport_loss_requires_review_immediately_and_after_checkpoint_recovery() {
        for (name, arguments, error) in [
            (
                "plugin__demo__send",
                json!({}),
                ToolError::Mcp(crate::mcp::McpError::Timeout("demo".into())),
            ),
            (
                "web_fetch",
                json!({"url":"https://example.com","method":"POST"}),
                ToolError::PostOutcomeUnknown("lost response".into()),
            ),
        ] {
            let call = ToolCall {
                id: "a".into(),
                name: name.into(),
                arguments: arguments.to_string(),
            };
            let mut guard = UncertainCalls::recover(&mut vec![]);
            let output = guard.error_output(&call, &error);
            assert!(guard.needs_approval(&call));
            let mut history = vec![
                Message::assistant("working", vec![call.clone()]),
                Message::tool(&call, output),
            ];
            assert!(UncertainCalls::recover(&mut history).needs_approval(&call));
        }
    }

    #[test]
    fn interrupted_configuration_apply_needs_approval_but_reads_do_not() {
        for name in [
            "configuration_write",
            "configuration_read",
            "plugin_settings_write",
            "plugin_settings_read",
        ] {
            let original = ToolCall {
                id: "interrupted".into(),
                name: name.into(),
                arguments: match name {
                    "configuration_write" => {
                        json!({"operation":"apply","params":{"plan_id":"saved-plan"}})
                    }
                    "plugin_settings_write" => {
                        json!({"operation":"unset","params":{"plugin_id":"demo","key":"mode"}})
                    }
                    "plugin_settings_read" => {
                        json!({"operation":"get","params":{"plugin_id":"demo"}})
                    }
                    _ => json!({"operation":"snapshot","params":{}}),
                }
                .to_string(),
            };
            let mut history = vec![Message::assistant("working", vec![original.clone()])];
            UncertainCalls::recover(&mut history);
            sanitize_tool_history(&mut history);
            let recovered = UncertainCalls::recover(&mut history);
            let retry = ToolCall {
                id: "retry".into(),
                ..original
            };
            assert_eq!(
                recovered.needs_approval(&retry),
                name.ends_with("_write"),
                "{name}"
            );
        }
    }

    #[test]
    fn interrupted_browser_and_ast_calls_require_explicit_replay_approval() {
        for name in ["browser", "ast_grep", "tool_status"] {
            let call = ToolCall {
                id: "interrupted-integration".into(),
                name: name.into(),
                arguments: json!({"operation":"snapshot"}).to_string(),
            };
            let mut history = vec![Message::assistant("working", vec![call.clone()])];
            let uncertain = UncertainCalls::recover(&mut history);
            assert_eq!(uncertain.needs_approval(&call), name != "tool_status");
        }
    }

    #[test]
    fn interrupted_language_server_query_requires_approval_before_retry() {
        let call = ToolCall {
            id: "lsp-query".into(),
            name: "lsp".into(),
            arguments: json!({"operation":"symbols","path":"src/lib.rs"}).to_string(),
        };
        let mut history = vec![Message::assistant("querying", vec![call.clone()])];
        let uncertain = UncertainCalls::recover(&mut history);
        assert!(uncertain.needs_approval(&call));
        assert!(has_unknown_effect(&history));
    }

    #[test]
    fn missing_file_changes_receipt_requires_approval_before_retry() {
        let call = ToolCall {
            id: "batch".into(),
            name: "file_changes".into(),
            arguments: json!({"operation":"apply","preview_id":"bound-plan"}).to_string(),
        };
        let mut history = vec![Message::assistant("applying", vec![call.clone()])];
        let uncertain = UncertainCalls::recover(&mut history);
        assert!(uncertain.needs_approval(&call));
        assert!(has_unknown_effect(&history));
    }

    struct Repeats {
        calls: AtomicUsize,
        call: ToolCall,
    }
    #[async_trait]
    impl Provider for Repeats {
        async fn complete(
            &self,
            messages: &[Message],
            _: &[ToolDefinition],
        ) -> Result<Completion, ProviderError> {
            let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
            if first {
                assert!(
                    messages
                        .iter()
                        .any(|message| message.content.starts_with(UNKNOWN_RESULT))
                );
            }
            Ok(Completion {
                reasoning: None,
                content: "reported".into(),
                tool_calls: if first {
                    vec![self.call.clone()]
                } else {
                    Vec::new()
                },
                usage: None,
                finish_reason: Some("stop".into()),
            })
        }
    }

    struct Decision {
        allow: bool,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl Approver for Decision {
        async fn approve(&self, description: &str, always: bool) -> ApprovalDecision {
            assert!(description.contains("effects are unknown"));
            assert!(!always);
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.allow {
                ApprovalDecision::AllowOnce
            } else {
                ApprovalDecision::Deny
            }
        }
    }

    #[tokio::test]
    async fn uncertain_command_cannot_bypass_denial_with_explicit_default_preview() {
        let root = std::env::temp_dir().join(format!("uncertain-command-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let result = root.join("result.txt");
        std::fs::write(&result, "once").unwrap();
        let command = "printf twice >> result.txt";
        let original = ToolCall {
            name: "run_command".into(),
            id: "old".into(),
            arguments: json!({"command":command}).to_string(),
        };
        let retry = ToolCall {
            id: "new".into(),
            arguments: json!({"command":command,"preview":false,"network":false}).to_string(),
            ..original.clone()
        };
        let preview = ToolCall {
            arguments: json!({"command":command,"preview":true}).to_string(),
            ..original.clone()
        };
        assert_ne!(effect_key(&original), effect_key(&preview));
        for (args, equivalent) in [
            (
                json!({"command":command, "network":null, "cwd":".", "label":"retry", "extra":false}),
                true,
            ),
            (json!({"command":command, "network":true}), false),
            (json!({"command":command, "cwd":"other"}), false),
        ] {
            let other = ToolCall {
                arguments: args.to_string(),
                ..original.clone()
            };
            assert_eq!(effect_key(&original) == effect_key(&other), equivalent);
        }
        let approval = Arc::new(Decision {
            allow: false,
            calls: AtomicUsize::new(0),
        });
        let tools = ToolRegistry::new(&root, ApprovalMode::FullAccess)
            .unwrap()
            .with_approver(approval.clone());
        let agent = Agent::new(
            Arc::new(Repeats {
                calls: AtomicUsize::new(0),
                call: retry,
            }),
            tools,
            AgentConfig {
                max_turns: 2,
                system_prompt: "test".into(),
                context_window: 32000,
                token_budget: None,
            },
        );
        agent
            .run_with_history(
                vec![Message::assistant("working", vec![original])],
                "continue",
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(result).unwrap(), "once");
        assert_eq!(approval.calls.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn uncertain_write_needs_fresh_approval_even_with_workspace_access() {
        for allow in [false, true] {
            let root = std::env::temp_dir().join(format!("uncertain-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            let approval = Arc::new(Decision {
                allow,
                calls: AtomicUsize::new(0),
            });
            let tools = ToolRegistry::new(&root, ApprovalMode::WorkspaceAccess)
                .unwrap()
                .with_approver(approval.clone());
            let agent = Agent::new(
                Arc::new(Repeats {
                    calls: AtomicUsize::new(0),
                    call: call("new"),
                }),
                tools,
                AgentConfig {
                    max_turns: 2,
                    system_prompt: "test".into(),
                    context_window: 32000,
                    token_budget: None,
                },
            );
            agent
                .run_with_history(
                    vec![Message::assistant("working", vec![call("old")])],
                    "continue",
                )
                .await
                .unwrap();
            assert_eq!(approval.calls.load(Ordering::SeqCst), 1);
            assert_eq!(root.join("result.txt").exists(), allow);
            if allow {
                assert_eq!(
                    std::fs::read_to_string(root.join("result.txt")).unwrap(),
                    "once"
                );
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    struct ConfigurationWrites(AtomicUsize);

    #[async_trait]
    impl crate::ConfigurationHost for ConfigurationWrites {
        async fn execute(
            &self,
            operation: &str,
            params: serde_json::Value,
        ) -> Result<serde_json::Value, crate::tools::ToolError> {
            assert_eq!(operation, "apply");
            assert_eq!(params, json!({"plan_id":"saved-plan"}));
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"applied":true}))
        }

        fn approval_description(&self, plan_id: &str) -> Result<String, crate::tools::ToolError> {
            if plan_id != "saved-plan" {
                return Err(crate::tools::ToolError::UnknownTool(
                    "expired configuration plan".into(),
                ));
            }
            Ok("Apply saved configuration plan".into())
        }
    }

    #[tokio::test]
    async fn expired_or_read_only_configuration_replays_never_request_approval() {
        for mode in [
            ApprovalMode::ReadOnly,
            ApprovalMode::Strict,
            ApprovalMode::Smart,
            ApprovalMode::WorkspaceAccess,
            ApprovalMode::FullAccess,
        ] {
            let approval = Arc::new(Decision {
                allow: true,
                calls: AtomicUsize::new(0),
            });
            let host = Arc::new(ConfigurationWrites(AtomicUsize::new(0)));
            let tools = ToolRegistry::new(std::env::temp_dir(), mode)
                .unwrap()
                .with_approver(approval.clone())
                .with_configuration_host(host.clone());
            for plan_id in if mode == ApprovalMode::ReadOnly {
                vec!["expired", "saved-plan"]
            } else {
                vec!["expired"]
            } {
                let call = ToolCall {
                    id: "retry".into(),
                    name: "configuration_write".into(),
                    arguments: json!({"operation":"apply","params":{"plan_id":plan_id}})
                        .to_string(),
                };
                assert!(tools.approve_uncertain_replay(&call).await.is_err());
            }
            assert_eq!(approval.calls.load(Ordering::SeqCst), 0);
            assert_eq!(host.0.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn uncertain_configuration_apply_requires_one_time_approval_even_in_full_access() {
        for allow in [false, true] {
            let approval = Arc::new(Decision {
                allow,
                calls: AtomicUsize::new(0),
            });
            let host = Arc::new(ConfigurationWrites(AtomicUsize::new(0)));
            let tools = ToolRegistry::new(std::env::temp_dir(), ApprovalMode::FullAccess)
                .unwrap()
                .with_approver(approval.clone())
                .with_configuration_host(host.clone());
            let previous = ToolCall {
                id: "interrupted".into(),
                name: "configuration_write".into(),
                arguments: json!({"operation":"apply","params":{"plan_id":"saved-plan"}})
                    .to_string(),
            };
            let agent = Agent::new(
                Arc::new(Repeats {
                    calls: AtomicUsize::new(0),
                    call: ToolCall {
                        id: "retry".into(),
                        ..previous.clone()
                    },
                }),
                tools,
                AgentConfig {
                    max_turns: 2,
                    system_prompt: "test".into(),
                    context_window: 32000,
                    token_budget: None,
                },
            );
            agent
                .run_with_history(
                    vec![Message::assistant("working", vec![previous])],
                    "continue",
                )
                .await
                .unwrap();
            assert_eq!(approval.calls.load(Ordering::SeqCst), 1);
            assert_eq!(host.0.load(Ordering::SeqCst), usize::from(allow));
        }
    }
}
