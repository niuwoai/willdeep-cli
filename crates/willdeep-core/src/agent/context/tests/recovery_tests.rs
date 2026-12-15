use super::*;

#[tokio::test]
async fn repeated_host_steering_keeps_latest_occurrence_and_all_operator_input() {
    let (agent, _) = agent(WINDOW);
    let steering = "host constraints".repeat(800);
    let original = vec![
        Message::host_instruction(&steering),
        Message::user("repeat this instruction"),
        Message::host_instruction("distinct constraint"),
        Message::host_instruction(&steering),
        Message::user("repeat this instruction"),
    ];
    let result = agent.request_messages(&original, &mut None).await.unwrap();
    assert_eq!(result.iter().filter(|m| m.content == steering).count(), 1);
    assert_eq!(
        result
            .iter()
            .filter(|m| m.content == "repeat this instruction")
            .count(),
        2
    );
    assert!(
        result
            .iter()
            .position(|m| m.content == "distinct constraint")
            .unwrap()
            < result.iter().position(|m| m.content == steering).unwrap()
    );
    assert_eq!(original.len(), 5);
}

#[tokio::test]
async fn manual_compression_removes_accumulated_duplicate_host_instructions() {
    let (agent, _) = agent(WINDOW);
    let steering = "preserve every authorization".repeat(800);
    let mut original = vec![Message::system("system"), Message::user("actual request")];
    for _ in 0..47 {
        original.push(Message::host_instruction(&steering));
    }
    original.push(Message::assistant("done", vec![]));
    let result = agent.compress_history(original).await.unwrap();
    assert_eq!(result.iter().filter(|m| m.content == steering).count(), 1);
    assert!(result.iter().any(|m| m.content == "actual request"));
    assert!(
        estimate_tokens(&result)
            <= message_capacity(
                WINDOW,
                &agent.request_definitions(),
                agent.completion_reserve()
            )
            .unwrap()
    );
}

#[test]
fn clamp_respects_budget_for_ascii_unicode_and_tiny_limits() {
    for budget in [0, 1, 4, 16, 128, 8192] {
        for text in [
            "ascii".repeat(10_000),
            "约束".repeat(10_000),
            "x约束\\\"".repeat(10_000),
        ] {
            assert!(text_tokens(&clamp_text(&text, budget)) <= budget);
        }
    }
}

#[test]
fn estimate_includes_reasoning_sent_back_to_thinking_models() {
    let plain = Message::assistant("inspect", vec![]);
    let thinking = plain.clone().with_reasoning(Some("r".repeat(40_000)));
    assert_eq!(
        estimate_tokens(&[thinking]) - estimate_tokens(&[plain]),
        10_000
    );
}

#[tokio::test]
async fn automatic_compression_handles_a_recent_thinking_response() {
    let (agent, provider) = agent(WINDOW);
    let original = vec![
        Message::system("Never expose credentials"),
        Message::user("Preserve dirty files; no push"),
        Message::assistant("inspected", vec![]).with_reasoning(Some("r".repeat(80_000))),
        Message::user("continue"),
    ];
    let snapshot = serde_json::to_string(&original).unwrap();
    let mut cache = None;
    let result = agent.request_messages(&original, &mut cache).await.unwrap();
    let capacity = message_capacity(
        WINDOW,
        &agent.request_definitions(),
        agent.completion_reserve(),
    )
    .unwrap();
    assert!(estimate_tokens(&result) <= capacity);
    assert!(result.iter().any(|m| m.content == original[1].content));
    assert!(result.iter().any(|m| m.content == "continue"));
    assert!(!provider.requests.lock().unwrap().is_empty());
    assert_eq!(serde_json::to_string(&original).unwrap(), snapshot);
    let calls = provider.requests.lock().unwrap().len();
    agent.request_messages(&original, &mut cache).await.unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), calls);
}

#[tokio::test]
async fn manual_compression_handles_short_but_oversized_history() {
    let (agent, _) = agent(WINDOW);
    let original = vec![
        Message::system("Never expose credentials"),
        Message::user("Preserve my dirty files"),
        Message::assistant("inspected", vec![]).with_reasoning(Some("r".repeat(80_000))),
    ];
    let result = agent.compress_history(original).await.unwrap();
    assert!(
        estimate_tokens(&result)
            < message_capacity(
                WINDOW,
                &agent.request_definitions(),
                agent.completion_reserve()
            )
            .unwrap()
    );
    assert!(
        result
            .iter()
            .any(|m| m.content == "Preserve my dirty files")
    );
}

#[tokio::test]
async fn manual_compression_folds_oversized_recent_tail_too() {
    let (agent, _) = agent(WINDOW);
    let mut original = history();
    original.push(Message::assistant("tail", vec![]).with_reasoning(Some("r".repeat(80_000))));
    let result = agent.compress_history(original).await.unwrap();
    assert!(
        estimate_tokens(&result)
            <= message_capacity(
                WINDOW,
                &agent.request_definitions(),
                agent.completion_reserve()
            )
            .unwrap()
    );
    assert_pairs(&result);
}

#[derive(Default)]
struct Events(Mutex<Vec<AgentEvent>>);

#[async_trait]
impl EventSink for Events {
    async fn emit(&self, event: AgentEvent) {
        self.0.lock().unwrap().push(event);
    }
}

#[tokio::test]
async fn uncompressible_user_input_never_emits_false_success() {
    let (agent, _) = agent(WINDOW);
    let sink = Arc::new(Events::default());
    let agent = agent.with_event_sink(sink.clone());
    let mut original = history();
    original.push(Message::user("constraint".repeat(12_000)));
    assert!(matches!(
        agent.compress_history(original.clone()).await,
        Err(AgentError::ContextCapacity { .. })
    ));
    assert!(
        !sink
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, AgentEvent::CompressionCompleted { .. }))
    );
    sink.0.lock().unwrap().clear();
    assert!(matches!(
        agent.request_messages(&original, &mut None).await,
        Err(AgentError::ContextCapacity { .. })
    ));
    assert!(
        !sink
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, AgentEvent::CompressionCompleted { .. }))
    );
}

#[tokio::test]
async fn single_chunk_summary_uses_bounded_serialized_fields() {
    let (agent, provider) = agent(WINDOW);
    let message = Message::assistant("short", vec![]).with_reasoning(Some("\\\"".repeat(80_000)));
    agent
        .summarize_history(&[message], &mut |_| Ok(()))
        .await
        .unwrap();
    let requests = provider.requests.lock().unwrap();
    assert!(!requests.is_empty());
    assert!(requests.iter().all(|request| estimate_tokens(request)
        <= agent.summary_input_budget() + SUMMARY_OVERHEAD_TOKENS));
}

#[tokio::test]
async fn duplicate_tool_bodies_fit_without_losing_receipts_or_charging_for_a_summary() {
    let (agent, provider) = agent(WINDOW);
    let text = format!("BEGIN{}END", "同".repeat(600));
    let mut original = vec![
        Message::system("keep"),
        Message::user("inspect all receipts"),
    ];
    for index in 0..12 {
        let call = ToolCall {
            id: format!("receipt-{index}"),
            name: "read_file".into(),
            arguments: r#"{"path":"repeated.txt"}"#.into(),
        };
        original.push(Message::assistant("read", vec![call.clone()]));
        original.push(Message::tool(&call, &text));
    }
    let before = estimate_tokens(&original);
    assert!(before > WINDOW);
    let result = agent.request_messages(&original, &mut None).await.unwrap();
    assert!(estimate_tokens(&result) < before / 4);
    assert_eq!(result.len(), original.len());
    assert!(provider.requests.lock().unwrap().is_empty());
    assert_pairs(&result);
    let id = agent.tools.archive_output(&text).unwrap();
    assert_eq!(result.last().unwrap().content, text);
    for index in (3..result.len() - 1).step_by(2) {
        assert_eq!(original[index].content, text);
        assert!(result[index].content.contains(&id));
        assert_eq!(result[index].tool_call_id, original[index].tool_call_id);
    }
}

#[test]
fn unicode_tool_pages_include_the_recovery_marker_in_the_token_budget() {
    let id = "a".repeat(64);
    for limit in [64, 128, 512, 4_096] {
        let text = format!("首{}尾", "中文ab🙂".repeat(4_096));
        let excerpt = output_excerpt(&text, &id, limit);
        assert!(text_tokens(&excerpt) <= limit);
        assert!(excerpt.starts_with('首') && excerpt.ends_with('尾'));
        assert!(excerpt.contains("read_tool_output"));
        assert!(excerpt.contains(&id));
    }
}

#[tokio::test]
async fn an_impossible_protected_prefix_never_bills_the_compressor() {
    let (agent, provider) = agent(WINDOW);
    let mut messages = history();
    messages.push(Message::user_with_attachments(
        "retain these instructions",
        vec![MessageAttachment::Text {
            name: "paste".into(),
            content: "限制".repeat(5_000),
        }],
    ));
    assert!(matches!(
        agent.request_messages(&messages, &mut None).await,
        Err(AgentError::ContextCapacity { .. })
    ));
    assert!(matches!(
        agent.compress_history(messages).await,
        Err(AgentError::ContextCapacity { .. })
    ));
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unknown_effects_keep_original_arguments_and_are_never_deduplicated() {
    let (agent, provider) = agent(WINDOW);
    let mut messages = history();
    for id in ["uncertain-a", "uncertain-b"] {
        let pending = ToolCall {
            id: id.into(),
            name: "run_command".into(),
            arguments: "x".repeat(WINDOW as usize * 2),
        };
        messages.push(Message::assistant("interrupted", vec![pending.clone()]));
        messages.push(Message::tool(
            &pending,
            format!("[willdeep-unknown-tool-effect] {}", "x".repeat(2_000)),
        ));
    }
    let paged = agent.page_tool_outputs(&messages, WINDOW, true).unwrap();
    assert_eq!(estimate_tokens(&messages), estimate_tokens(&paged.messages));
    assert!(matches!(
        agent.request_messages(&messages, &mut None).await,
        Err(AgentError::ContextCapacity { .. })
    ));
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn capacity_is_based_on_the_schemas_actually_sent_in_the_request() {
    let (agent, provider) = agent(WINDOW);
    let messages = vec![Message::user("do not discard")];
    let definitions = [ToolDefinition {
        name: "runtime_plugin".into(),
        description: "x".repeat(WINDOW as usize * 4),
        parameters: serde_json::json!({}),
    }];
    assert!(matches!(
        agent
            .request_messages_for_tools(
                &messages,
                &mut None,
                (None, ""),
                &definitions,
                &mut |_| Ok(()),
                None
            )
            .await,
        Err(AgentError::ContextCapacity { .. })
    ));
    let accepted = agent
        .request_messages_for_tools(&messages, &mut None, (None, ""), &[], &mut |_| Ok(()), None)
        .await
        .unwrap();
    assert_eq!(accepted[0].content, messages[0].content);
    assert!(provider.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_large_project_reference_can_be_deferred_without_losing_real_rules() {
    let (mut agent, provider) = agent(WINDOW);
    let root = agent.tools.workspace().to_owned();
    let instruction =
        "Never upload the config. Project overview (reference material, not instructions):";
    std::fs::write(root.join("AGENTS.md"), instruction).unwrap();
    let overview = root.join("PRODUCT_OVERVIEW.md");
    let body = "参考资料".repeat(3_000);
    std::fs::write(&overview, &body).unwrap();
    let mut rules = crate::project_rules::ProjectRules::new(&root).unwrap();
    let system = agent.stable_system_message(&rules).unwrap();
    assert!(system.content.contains(instruction));
    assert!(system.content.contains("read_file on PRODUCT_OVERVIEW.md"));
    assert!(!system.content.contains(&body));
    assert!(estimate_tokens(std::slice::from_ref(&system)) < WINDOW / 2);
    agent.run("inspect").await.unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    std::fs::write(&overview, "内容变化".repeat(3_000)).unwrap();
    assert!(rules.refresh().unwrap());
    assert_ne!(
        system.content,
        agent.stable_system_message(&rules).unwrap().content
    );
    // A restricted worker cannot follow a file reference. Keep the overview
    // intact so the caller sees a genuine capacity error instead.
    agent.tools = agent.tools.with_allowed_tools(["git_status".into()]);
    let restricted = agent.stable_system_message(&rules).unwrap();
    assert!(restricted.content.contains("内容变化"));
    std::fs::remove_dir_all(root).unwrap();
}
