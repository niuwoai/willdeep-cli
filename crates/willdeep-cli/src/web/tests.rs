use super::session_access::{cached_session_workspace, remember_session_workspace};
use super::*;

#[test]
fn only_the_leading_tilde_is_expanded_in_a_workspace_path() {
    let home = Some(OsStr::new("/home/tester"));
    assert_eq!(shellexpand_home_with_home("~", home), "/home/tester");
    assert_eq!(
        shellexpand_home_with_home("~/Sites/app", home),
        "/home/tester/Sites/app"
    );
    // 这是路径不是 shell 命令：`~other`、变量与通配符一律原样留着，
    // 交给 canonicalize 去失败，而不是在这里猜用户想要什么。
    assert_eq!(shellexpand_home_with_home("~other/app", home), "~other/app");
    assert_eq!(shellexpand_home_with_home("$HOME/app", home), "$HOME/app");
    assert_eq!(shellexpand_home_with_home("/abs/path", home), "/abs/path");
    assert_eq!(
        shellexpand_home_with_home("relative/path", home),
        "relative/path"
    );
    assert_eq!(shellexpand_home_with_home("~other", home), "~other");
    assert_eq!(shellexpand_home_with_home("~\\app", home), "~\\app");
    assert_eq!(
        shellexpand_home_with_home("~/app/$HOME/*", home),
        "/home/tester/app/$HOME/*"
    );
}

#[test]
fn workspace_path_expansion_preserves_a_missing_or_empty_home() {
    for value in [
        "",
        "~",
        "~/Sites/app",
        "~other/app",
        "$HOME/app",
        "/abs/path",
        "relative/path",
    ] {
        assert_eq!(shellexpand_home_with_home(value, None), value);
    }
    let empty_home = Some(OsStr::new(""));
    assert_eq!(shellexpand_home_with_home("~", empty_home), "");
    assert_eq!(
        shellexpand_home_with_home("~/Sites/app", empty_home),
        "/Sites/app"
    );
}

#[test]
fn workspace_path_expansion_uses_the_supplied_home_verbatim() {
    for (home, expected) in [
        ("/home/first", "/home/first/app"),
        ("/home/second/", "/home/second//app"),
        ("/home/测试", "/home/测试/app"),
    ] {
        assert_eq!(
            shellexpand_home_with_home("~/app", Some(OsStr::new(home))),
            expected
        );
    }
}

#[cfg(unix)]
#[test]
fn workspace_path_expansion_preserves_lossy_non_unicode_home_handling() {
    use std::os::unix::ffi::OsStrExt;

    let home = Some(OsStr::from_bytes(b"/home/\xff"));
    assert_eq!(shellexpand_home_with_home("~", home), "/home/\u{fffd}");
    assert_eq!(
        shellexpand_home_with_home("~/app", home),
        "/home/\u{fffd}/app"
    );
}

/// 浏览器拿到的事件里不能有正文，标题也要打码截断。
///
/// 这是第二层白名单：协议那边的 `PublicKernelEvent` 已经不带 body，但 Web
/// 仍然自己投影一次，好让协议将来加字段时不会自动流到浏览器。
#[test]
fn the_browser_projection_carries_no_event_body() {
    let mut event = willdeep_core::kernel::host_event(
        uuid::Uuid::nil(),
        willdeep_runtime_protocol::EventSource::External,
        "external.notice",
        willdeep_runtime_protocol::EventPriority::Normal,
        willdeep_core::kernel::InterruptPolicy::YieldAtBoundary,
        "deploy failed: sk-abcdefghijklmnop0123",
        Some("full log tail with secrets".to_owned()),
        None,
        true,
    );
    event.merge_count = 3;
    let projected = web_kernel_event(&event);
    let encoded = serde_json::to_string(&projected).expect("serialize");
    assert!(!encoded.contains("full log tail"), "正文不进浏览器");
    // 打码走的是命令审批那一套规则（`redact_credentials`），所以样例得是
    // 它真的认得的形状：一个够长的 `sk-` 前缀密钥。
    assert!(!encoded.contains("sk-abcdefghijklmnop0123"), "凭据要打码");
    assert_eq!(projected.merge_count, 3);
    assert!(projected.requires_user_action);
    assert_eq!(projected.source, "external");
    assert_eq!(projected.delivery_state, "pending");
}

fn workspace(path: &str, active: bool) -> crate::daemon::RuntimeWorkspace {
    crate::daemon::RuntimeWorkspace {
        schema: 1,
        id: uuid::Uuid::new_v4(),
        name: path.to_owned(),
        root: PathBuf::from(path),
        access: crate::daemon::WorkspaceAccess::Smart,
        approval_mode_configured: true,
        provider_profile: None,
        skills: Vec::new(),
        mcp_servers: Vec::new(),
        created_at: 1,
        updated_at: 1,
        active,
    }
}

#[test]
fn workspace_summary_carries_the_approval_guide_marker() {
    for configured in [false, true] {
        let mut item = workspace("/workspace/first", false);
        item.approval_mode_configured = configured;
        let summary = serde_json::to_value(WorkspaceSummary::from(item)).unwrap();
        assert_eq!(summary["approval_mode_configured"], configured);
        assert_eq!(summary["access"], "smart");
    }
}

#[test]
fn workspace_approval_conflict_maps_to_http_409() {
    let response =
        WebError::from_workspace_approval(crate::daemon::WorkspaceApprovalError::Conflict)
            .into_response();
    assert_eq!(response.status(), StatusCode::CONFLICT);
}

#[test]
fn workspace_approval_request_requires_a_path_and_an_explicit_valid_mode() {
    for mode in ["strict", "smart", "workspace_write", "full_access"] {
        let value = serde_json::json!({ "path": "/allowed", "approval_mode": mode });
        let request: WorkspaceApprovalModeRequest = serde_json::from_value(value).unwrap();
        assert!(
            !request.confirm,
            "full access must never be confirmed by default"
        );
        let expected = if mode == "full_access" {
            Err(ApprovalModeRejection::FullAccessNeedsConfirmation)
        } else {
            Ok(())
        };
        assert_eq!(
            check_session_approval_mode(
                crate::daemon::WorkspaceAccess::Smart,
                request.approval_mode,
                request.confirm
            ),
            expected
        );
    }
    for value in [
        serde_json::json!({ "path": "/allowed" }),
        serde_json::json!({ "approval_mode": "smart" }),
        serde_json::json!({ "path": "/allowed", "approval_mode": "auto" }),
        serde_json::json!({ "path": "/allowed", "approval_mode": "smart", "confirm": "true" }),
        serde_json::json!({ "path": "/allowed", "approval_mode": "full_access", "trusted": true }),
    ] {
        assert!(serde_json::from_value::<WorkspaceApprovalModeRequest>(value).is_err());
    }
}

#[tokio::test]
async fn workspace_approval_route_rejects_remote_writes_before_contacting_runtime() {
    let state = suggestion_state_at(std::path::Path::new("/nonexistent-web-approval-home"));
    let result = set_workspace_approval_mode(
        State(state),
        Json(WorkspaceApprovalModeRequest {
            path: "/not-allowed".into(),
            approval_mode: crate::daemon::WorkspaceAccess::FullAccess,
            confirm: true,
        }),
    )
    .await;
    let response = match result {
        Ok(_) => panic!("remote writes must be refused"),
        Err(error) => error.into_response(),
    };
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[test]
fn workspace_selection_rejects_unknown_paths() {
    let allowed = vec![workspace("/workspace/a", false)];
    assert!(select_registered_workspace(allowed.clone(), Some("/workspace/b")).is_err());
    assert_eq!(
        select_registered_workspace(allowed, None).unwrap().root,
        PathBuf::from("/workspace/a")
    );
}

#[test]
fn workspace_selection_prefers_the_active_allowed_registration() {
    let allowed = vec![
        workspace("/workspace/a", false),
        workspace("/workspace/b", true),
    ];
    assert_eq!(
        select_registered_workspace(allowed, None).unwrap().root,
        PathBuf::from("/workspace/b")
    );
}

#[test]
fn loopback_web_servers_see_every_registered_workspace() {
    // 回环实例里，`+` 已经能把任意目录加进来；注册表里的常用工作区不该再被
    // 启动参数挡住。白名单同时扩到注册表全部，插件与会话边界和选择器一致。
    let root =
        std::env::temp_dir().join(format!("willdeep-web-workspaces-{}", uuid::Uuid::new_v4()));
    let first = root.join("a");
    let second = root.join("b");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let registered = vec![
        workspace(first.to_str().unwrap(), true),
        workspace(second.to_str().unwrap(), false),
    ];
    let mut allowed = vec![first.clone()];
    let visible = web_workspace_allowlist(registered, &mut allowed, true);
    assert_eq!(
        visible
            .iter()
            .map(|workspace| workspace.root.clone())
            .collect::<Vec<_>>(),
        vec![first.clone(), second.clone()]
    );
    assert_eq!(
        allowed,
        vec![first.clone(), second.clone()],
        "selection, sessions and plugins must share one allowlist"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn loopback_web_servers_hide_registered_workspaces_that_are_gone() {
    let root = std::env::temp_dir().join(format!("willdeep-web-gone-{}", uuid::Uuid::new_v4()));
    let existing = root.join("existing");
    std::fs::create_dir_all(&existing).unwrap();
    let registered = vec![
        workspace(existing.to_str().unwrap(), false),
        workspace(root.join("deleted").to_str().unwrap(), false),
    ];
    let mut allowed = Vec::new();
    let visible = web_workspace_allowlist(registered, &mut allowed, true);
    assert_eq!(
        visible
            .iter()
            .map(|workspace| workspace.root.clone())
            .collect::<Vec<_>>(),
        vec![existing.clone()]
    );
    assert_eq!(allowed, vec![existing]);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn exposed_web_servers_stay_inside_the_startup_allowlist() {
    let registered = vec![
        workspace("/workspace/a", true),
        workspace("/workspace/b", false),
    ];
    let mut allowed = vec![PathBuf::from("/workspace/a")];
    let visible = web_workspace_allowlist(registered, &mut allowed, false);
    assert_eq!(
        visible
            .iter()
            .map(|workspace| workspace.root.clone())
            .collect::<Vec<_>>(),
        vec![PathBuf::from("/workspace/a")]
    );
    assert_eq!(
        allowed,
        vec![PathBuf::from("/workspace/a")],
        "a non-loopback server must not widen its allowlist"
    );
}
// 「空会话不进 Web 历史」「只有附件也算用户输入」这两条语义，
// 现在由 willdeep_core::session 的 digest 测试覆盖。
#[test]
fn streaming_client_events_preserve_text_and_localize_retry_wait() {
    let event = client_event(serde_json::json!({"type":"assistant_text_delta", "text":"正在生成正文", "internal":"hidden"}), Language::ZhCn).unwrap();
    assert_eq!(event["text"], "正在生成正文");
    assert!(event.get("internal").is_none());
    // 旧 Runtime 的增量不带模型：转给前端时也不许凭空造一个。
    assert!(event.get("model").is_none(), "{event}");
    // 带了模型的才原样往下传，空白的不算。
    let event = client_event(
        serde_json::json!({"type":"assistant_text_delta", "text":"正文", "model":" glm-5 "}),
        Language::ZhCn,
    )
    .unwrap();
    assert_eq!(event["model"], "glm-5");
    let event = client_event(
        serde_json::json!({"type":"assistant_text", "text":"定稿", "model":"Qwen3.8-27B"}),
        Language::ZhCn,
    )
    .unwrap();
    assert_eq!(event["type"], "thought");
    assert_eq!(event["model"], "Qwen3.8-27B");
    // 思维链增量同样只传文本和类型，前端据此画「思考中」尾巴行。
    let event = client_event(
        serde_json::json!({"type":"reasoning_delta", "text":"先看日志", "internal":"hidden"}),
        Language::ZhCn,
    )
    .unwrap();
    assert_eq!(event["type"], "reasoning_delta");
    assert_eq!(event["text"], "先看日志");
    assert!(event.get("internal").is_none());
    let event = client_event(
        serde_json::json!({"type":"provider_retry_wait", "delay_ms":1500}),
        Language::En,
    )
    .unwrap();
    assert_eq!(event["label"], "Waiting to retry · 2s");
    assert!(client_event(serde_json::json!({"type":"usage_snapshot"}), Language::En).is_none());
    assert!(client_event(serde_json::json!({"type":"subagent_usage"}), Language::En).is_none());
    let turn_zh = client_event(
        serde_json::json!({"type":"turn_started","turn":2}),
        Language::ZhCn,
    )
    .unwrap();
    assert_eq!(turn_zh["label"], "正在思考 · 第 2 轮");
    let turn_en = client_event(
        serde_json::json!({"type":"turn_started","turn":2}),
        Language::En,
    )
    .unwrap();
    assert_eq!(turn_en["label"], "Thinking · turn 2");
    let turn_ja = client_event(
        serde_json::json!({"type":"turn_started","turn":2}),
        Language::Ja,
    )
    .unwrap();
    assert_eq!(turn_ja["label"], "思考中 · 第 2 ターン");
    assert_eq!(
        client_event(
            serde_json::json!({"type":"model_request_started"}),
            Language::ZhCn
        )
        .unwrap()["label"],
        "等待模型回复"
    );
    assert_eq!(
        client_event(
            serde_json::json!({"type":"model_request_started"}),
            Language::En
        )
        .unwrap()["label"],
        "Waiting for model"
    );
    assert_eq!(
        client_event(
            serde_json::json!({"type":"model_request_started"}),
            Language::Ja
        )
        .unwrap()["label"],
        "モデルの応答待ち"
    );
}

#[test]
fn embedded_frontend_exists() {
    assert!(WebAssets::get("index.html").is_some());
}
#[test]
fn child_retry_event_preserves_identity_and_redacts_private_fields() {
    let id = uuid::Uuid::new_v4();
    let mut event = crate::agent_event_json(willdeep_core::AgentEvent::SubagentRetryWait {
        id,
        attempt: 2,
        delay: std::time::Duration::from_millis(1500),
    });
    event["private"] = serde_json::json!("hidden");
    let public = client_event(event, Language::En).unwrap();
    assert_eq!(public["type"], "subagent_retry_wait");
    assert_eq!(public["id"], id.to_string());
    assert_eq!(public["attempt"], 2);
    assert_eq!(public["delay_ms"], 1500);
    assert_eq!(
        public["label"],
        format!(
            "Subagent {} · Waiting to retry 2 · 2s",
            &id.to_string()[..8]
        )
    );
    assert!(public.get("private").is_none());
}
#[test]
fn tool_events_are_redacted_for_sse() {
    let event=client_event(serde_json::json!({"type":"tool_completed","name":"read_file","output":"secret","is_error":false}),Language::En).unwrap();
    assert!(event.get("output").is_none());
}

#[test]
fn child_proposal_events_forward_only_a_valid_pending_proposal_identity() {
    let id = uuid::Uuid::new_v4();
    for (name, is_error, raw, expected) in [
        ("start_session", false, id.to_string(), Some(id)),
        ("start_session", true, id.to_string(), None),
        ("other_tool", false, id.to_string(), None),
        ("start_session", false, "bad UUID".into(), None),
    ] {
        let event = client_event(
            serde_json::json!({"type":"tool_completed", "name": name, "is_error": is_error,
            "child_proposal_id": raw, "output": "private fixture", "arguments": "private fixture"}),
            Language::En,
        )
        .unwrap();
        assert_eq!(
            event["child_proposal_id"],
            serde_json::to_value(expected).unwrap()
        );
        assert!(event.get("output").is_none() && event.get("arguments").is_none());
    }
}

#[test]
fn command_events_show_redacted_action_instead_of_tool_name() {
    for (kind, is_error, prefix) in [
        ("tool_requested", false, "Running command"),
        ("tool_completed", false, "Ran command"),
        ("tool_completed", true, "Command failed"),
    ] {
        let event = client_event(
            serde_json::json!({
                "type": kind,
                "name": "run_command",
                "detail": "git status …",
                "is_error": is_error,
                "arguments": "private arguments",
            }),
            Language::En,
        )
        .unwrap();
        assert_eq!(event["label"], format!("{prefix}: git status …"));
        assert!(event["detail"].is_null());
        assert!(event.get("arguments").is_none());
    }
    let old = client_event(
        serde_json::json!({"type":"tool_requested","name":"run_command"}),
        Language::En,
    )
    .unwrap();
    assert_eq!(old["label"], "Running command");
}

#[test]
fn successful_plan_receipts_reach_sse_without_raw_tool_payloads() {
    let plan: willdeep_core::conversation::Plan = serde_json::from_value(serde_json::json!({
        "summary":"", "steps":[
            {"id":"a", "text":"Build", "status":"in_progress"},
            {"id":"b", "text":"Install", "status":"in_progress"},
            {"id":"c", "text":"Verify", "status":"pending", "depends_on":["a","b"]}
        ]
    }))
    .unwrap();
    let output =
        serde_json::to_string(&willdeep_core::planning::Receipt::new(plan, false)).unwrap();
    let call = willdeep_core::ToolCall {
        id: "update-1".into(),
        name: "update_plan".into(),
        arguments: "private arguments".into(),
    };
    let event = crate::agent_event_json(willdeep_core::AgentEvent::ToolCompleted {
        call: call.clone(),
        output: output.clone(),
        is_error: false,
    });
    let public = client_event(event, Language::En).unwrap();
    assert_eq!(
        public["plan_update"]["running"],
        serde_json::json!(["a", "b"])
    );
    assert_eq!(
        public["plan_update"]["waiting"]["c"],
        serde_json::json!(["a", "b"])
    );
    assert!(public.get("arguments").is_none());
    assert!(public.get("output").is_none());
    let failed = crate::agent_event_json(willdeep_core::AgentEvent::ToolCompleted {
        call,
        output,
        is_error: true,
    });
    assert!(failed.get("plan_update").is_none());
}

#[test]
fn runtime_plan_updates_reach_sse_without_waiting_for_a_tool_result() {
    let plan = serde_json::from_value(serde_json::json!({"steps":[
        {"id":"a","text":"A","status":"done","job_id":"job_a"},
        {"id":"b","text":"B","status":"in_progress","job_id":"job_b"},
        {"id":"c","text":"C","status":"pending","depends_on":["a","b"]}
    ]}))
    .unwrap();
    let event = crate::agent_event_json(willdeep_core::AgentEvent::PlanUpdated(plan));
    let public = client_event(event, Language::En).unwrap();
    assert_eq!(public["type"], "plan_updated");
    assert_eq!(public["plan_update"]["running"], serde_json::json!(["b"]));
    assert_eq!(
        public["plan_update"]["waiting"]["c"],
        serde_json::json!(["b"])
    );
    assert_eq!(public["plan_update"]["plan"]["steps"][0]["status"], "done");
    assert!(public.get("output").is_none());
    assert!(public.get("arguments").is_none());
}
#[test]
fn workflow_updates_reach_web_sse_before_the_parent_turn_finishes() {
    let spec = serde_json::json!({
        "version":1,"id":"live-workflow","name":"Live workflow",
        "nodes":[{"id":"inspect","kind":"agent","profile":"generalist","prompt":"Inspect"}]
    });
    let id = uuid::Uuid::new_v4();
    let run = serde_json::from_value(serde_json::json!({
        "id":id,"parent_session_id":uuid::Uuid::new_v4(),"definition_id":"live-workflow",
        "spec":spec,"input":null,"limits":willdeep_core::workflow::WorkflowLimits::default(),
        "status":"running","nodes":[],"output":null,"report":null,"error":null,
        "created_at_ms":1,"finished_at_ms":null,"source_run_id":null,"acknowledged":false,"revision":1
    }))
    .unwrap();
    let mut event =
        crate::agent_event_json(willdeep_core::AgentEvent::WorkflowUpdated(Box::new(run)));
    event["arguments"] = serde_json::json!("private tool arguments");
    event["output"] = serde_json::json!("private tool output");
    let public = client_event(event, Language::En).unwrap();
    assert_eq!(public["type"], "workflow_updated");
    assert_eq!(public["workflow"]["id"], id.to_string());
    assert_eq!(public["workflow"]["status"], "running");
    assert_eq!(public["workflow"]["spec"]["nodes"][0]["id"], "inspect");
    assert!(public.get("output").is_none());
    assert!(public.get("arguments").is_none());
}

#[test]
fn ask_user_events_forward_question_and_answer_to_web_sse_without_raw_fields() {
    let call = willdeep_core::ToolCall {
        id: "ask-42".into(),
        name: "ask_user".into(),
        arguments: serde_json::json!({
            "question": "推荐 App 清单按哪个来源对齐？",
            "options": ["按 new83d 发布清单（推荐）", "沿用旧清单"]
        })
        .to_string(),
    };
    let requested = crate::agent_event_json(willdeep_core::AgentEvent::ToolRequested(call.clone()));
    let public_req = client_event(requested, Language::ZhCn).unwrap();
    assert_eq!(public_req["type"], "tool_requested");
    assert_eq!(public_req["name"], "ask_user");
    assert_eq!(
        public_req["ask_user"]["question"],
        "推荐 App 清单按哪个来源对齐？"
    );
    assert_eq!(public_req["ask_user"]["status"], "pending");
    assert!(public_req.get("arguments").is_none());

    let completed = crate::agent_event_json(willdeep_core::AgentEvent::ToolCompleted {
        call,
        output: "<user_answer>按 new83d 发布清单（推荐）</user_answer>".into(),
        is_error: false,
    });
    let public_done = client_event(completed, Language::ZhCn).unwrap();
    assert_eq!(public_done["type"], "tool_completed");
    assert_eq!(public_done["ask_user"]["status"], "answered");
    assert_eq!(
        public_done["ask_user"]["answer"],
        "按 new83d 发布清单（推荐）"
    );
    assert!(public_done.get("output").is_none());
    assert!(public_done.get("arguments").is_none());
}

#[test]
fn thought_events_are_compact_and_tool_arguments_stay_private() {
    let event = client_event(
        serde_json::json!({"type":"assistant_text","text":"x".repeat(500)}),
        Language::En,
    )
    .unwrap();
    assert_eq!(event["type"], "thought");
    assert!(event["text"].as_str().unwrap().chars().count() <= 240);
}
#[test]
fn validates_web_attachments() {
    let valid = vec![MessageAttachment::Image {
        name: "shot.png".into(),
        media_type: "image/png".into(),
        data: "AAAA".into(),
        width: 1,
        height: 1,
    }];
    assert!(validate_attachments(&valid).is_ok());
    let invalid = vec![MessageAttachment::Image {
        name: "shot.svg".into(),
        media_type: "image/svg+xml".into(),
        data: "AAAA".into(),
        width: 1,
        height: 1,
    }];
    assert!(validate_attachments(&invalid).is_err());
}
#[test]
fn skill_descriptions_hide_sensitive_metadata() {
    assert_eq!(
        safe_skill_description("password: example"),
        "[sensitive description hidden]"
    );
    assert_eq!(
        safe_skill_description("Review Rust code"),
        "Review Rust code"
    );
    assert!(safe_skill_description(&"x".repeat(500)).chars().count() <= 320);
}

#[test]
fn web_runtime_agent_summary_excludes_workspace_report_and_internal_errors() {
    let value = serde_json::to_value(WebRuntimeAgent {
        id: uuid::Uuid::new_v4(),
        parent_id: None,
        label: Some("reader".to_owned()),
        background: true,
        profile: Some("reader".to_owned()),
        model: Some("reader-model".to_owned()),
        status: runtime_status_name(willdeep_core::RuntimeStatus::Working),
        current_turn: 2,
        current_tool: Some("read_file".to_owned()),
        retry_wait: None,
        total_tokens: Some(100),
        elapsed_seconds: 12,
        finished_seconds_ago: None,
        worktree_branch: None,
        dedicated_worktree: false,
    })
    .unwrap();
    assert_eq!(value["status"], "working");
    assert!(value["finished_seconds_ago"].is_null());
    assert!(value.get("workspace").is_none());
    assert!(value.get("report").is_none());
    assert!(value.get("error").is_none());
}

#[test]
fn web_runtime_agent_reports_run_duration_and_time_since_completion() {
    let completed_at = now_seconds() - 120;
    let value = serde_json::to_value(web_runtime_agent(crate::daemon::tui_bridge::RemoteAgent {
        id: uuid::Uuid::new_v4(),
        parent_id: None,
        label: Some("root".to_owned()),
        background: false,
        profile: None,
        model: None,
        status: willdeep_core::RuntimeStatus::Done,
        current_turn: 0,
        current_tool: None,
        retry_wait: None,
        total_tokens: None,
        max_turns: None,
        token_budget: None,
        timeout_seconds: None,
        report: None,
        workspace: std::path::PathBuf::from("/tmp"),
        worktree_branch: None,
        dedicated_worktree: false,
        started_at: Some(completed_at - 30),
        created_at: 1,
        completed_at: Some(completed_at),
    }))
    .expect("serialize public agent summary");
    assert_eq!(value["elapsed_seconds"], 30);
    assert!(value["finished_seconds_ago"].as_u64().unwrap_or_default() >= 120);
}

#[test]
fn web_runtime_task_summary_keeps_public_state_without_private_payloads() {
    let task_id = uuid::Uuid::new_v4();
    let session_id = uuid::Uuid::new_v4();
    let agent_id = uuid::Uuid::new_v4();
    let value = serde_json::to_value(web_runtime_task(crate::daemon::tui_bridge::RemoteTask {
        id: task_id,
        session_id: Some(session_id),
        turn_id: None,
        agent_id: Some(agent_id),
        status: willdeep_runtime_protocol::TaskStatus::Failed,
        profile: Some("reader".to_owned()),
        created_at: 10,
        started_at: Some(20),
        completed_at: Some(32),
        exit_code: Some(17),
        failure_domain: Some(willdeep_runtime_protocol::FailureDomain::Tool),
    }))
    .expect("serialize public task summary");
    assert_eq!(value["id"], task_id.to_string());
    assert_eq!(value["session_id"], session_id.to_string());
    assert_eq!(value["agent_id"], agent_id.to_string());
    assert_eq!(value["status"], "failed");
    assert_eq!(value["elapsed_seconds"], 12);
    assert_eq!(value["exit_code"], 17);
    assert_eq!(value["failure_domain"], "tool");
    for private in [
        "workspace",
        "prompt",
        "command",
        "arguments",
        "output",
        "error",
        "report",
        "path",
        "config",
        "model",
        "pid",
    ] {
        assert!(
            value.get(private).is_none(),
            "private field {private} leaked"
        );
    }
}

#[test]
fn web_structured_logs_keep_relations_without_private_tool_payloads() {
    let agent_id = uuid::Uuid::new_v4();
    let task_id = uuid::Uuid::new_v4();
    let tool = serde_json::to_value(willdeep_runtime_protocol::RuntimeTool {
        id: uuid::Uuid::new_v4(),
        session_id: Some(uuid::Uuid::new_v4()),
        turn_id: Some(uuid::Uuid::new_v4()),
        task_id,
        agent_id,
        name: "read_file".to_owned(),
        status: willdeep_runtime_protocol::ToolStatus::Completed,
        started_at_ms: 10,
        completed_at_ms: Some(20),
    })
    .expect("serialize public tool");
    assert_eq!(tool["agent_id"], agent_id.to_string());
    assert_eq!(tool["task_id"], task_id.to_string());
    for private in [
        "arguments",
        "params",
        "output",
        "error",
        "workspace",
        "path",
    ] {
        assert!(
            tool.get(private).is_none(),
            "private field {private} leaked"
        );
    }

    let artifact = serde_json::to_value(willdeep_runtime_protocol::RuntimeArtifact {
        id: uuid::Uuid::new_v4(),
        kind: willdeep_runtime_protocol::ArtifactKind::WorkspaceChange,
        session_id: None,
        turn_id: None,
        task_id,
        agent_id,
        title: "Workspace changes".to_owned(),
        source_id: "snapshot-id".to_owned(),
        item_count: 3,
        created_at: 30,
    })
    .expect("serialize public artifact");
    assert_eq!(artifact["agent_id"], agent_id.to_string());
    assert_eq!(artifact["task_id"], task_id.to_string());
    for private in ["workspace", "path", "report", "error"] {
        assert!(
            artifact.get(private).is_none(),
            "private field {private} leaked"
        );
    }
}

#[test]
fn runtime_actions_require_the_target_in_the_selected_workspace_snapshot() {
    let approval_id = uuid::Uuid::new_v4();
    let question_id = uuid::Uuid::new_v4();
    let snapshot = crate::daemon::RuntimeSnapshot {
        queue: None,
        attention: Vec::new(),
        gates: vec![
            crate::daemon::RemoteGate::Approval {
                id: approval_id,
                parked: false,
                task_id: uuid::Uuid::new_v4(),
                description: "approval".to_owned(),
                always_allow_available: true,
                task_allow_available: false,
                allow_delayed_review: false,
            },
            crate::daemon::RemoteGate::Question {
                id: question_id,
                parked: false,
                task_id: uuid::Uuid::new_v4(),
                question: "question".to_owned(),
                options: vec!["A".to_owned()],
                multi_select: false,
            },
        ],
        agents: Vec::new(),
        tasks: Vec::new(),
        tools: Vec::new(),
        artifacts: Vec::new(),
        runtime_version: None,
        runtime_diagnostic: None,
        event_sequence: None,
        mobile: None,
    };
    assert!(snapshot_has_approval(&snapshot, approval_id));
    assert!(snapshot_has_question(&snapshot, question_id));
    assert!(!snapshot_has_approval(&snapshot, uuid::Uuid::new_v4()));
    assert!(!snapshot_has_agent(&snapshot, uuid::Uuid::new_v4()));
}

/// 轮询每两秒校验一次会话归属。归属只看工作区，会话文件没变就不该重读
/// ——长会话一次整读要几 MB。文件一变（比如会话被挪到别的工作区）必须重读，
/// 否则白名单挡不住。
#[test]
fn session_authorization_is_cached_until_the_session_file_changes() {
    let root = std::env::temp_dir().join(format!("web-session-cache-{}", uuid::Uuid::new_v4()));
    let workspace = root.join("workspace");
    let store = willdeep_core::SessionStore::new(&root);
    let mut session = willdeep_core::Session::new(workspace.clone(), None, "initial");
    store.save(&mut session).unwrap();
    let cache = std::sync::Mutex::new(HashMap::new());

    let stamp = session_file_stamp(&store, session.id);
    assert!(cached_session_workspace(&cache, session.id, stamp).is_none());
    let mut reads = 0;
    let found = remember_session_workspace(&cache, session.id, stamp, || {
        reads += 1;
        Some(workspace.clone())
    });
    assert_eq!(found, Some(workspace.clone()));
    assert_eq!(reads, 1);

    // 文件没变：直接命中缓存，不再读会话。
    assert_eq!(
        cached_session_workspace(&cache, session.id, stamp),
        Some(workspace.clone())
    );

    // 指纹变了必须失效。沿用旧缓存会把已经挪出白名单的会话继续放行。
    let moved = FileStamp {
        modified_nanos: stamp.modified_nanos.saturating_add(1),
        len: stamp.len,
    };
    assert!(cached_session_workspace(&cache, session.id, moved).is_none());
    let elsewhere = root.join("elsewhere");
    let reread = remember_session_workspace(&cache, session.id, moved, || {
        reads += 1;
        Some(elsewhere.clone())
    });
    assert_eq!(reread, Some(elsewhere.clone()));
    assert_eq!(reads, 2, "指纹变化必须触发一次新的读取");
    assert_eq!(
        cached_session_workspace(&cache, session.id, moved),
        Some(elsewhere)
    );

    // 读失败不写缓存：一次瞬时的文件错误不能变成永久的拒绝。
    let missing = uuid::Uuid::new_v4();
    assert!(remember_session_workspace(&cache, missing, stamp, || None).is_none());
    assert!(!cache.lock().unwrap().contains_key(&missing));
    std::fs::remove_dir_all(root).unwrap();
}

fn session_file_stamp(store: &willdeep_core::SessionStore, id: uuid::Uuid) -> FileStamp {
    FileStamp::of(&std::fs::metadata(store.path(id)).unwrap())
}

#[test]
fn turn_actions_require_the_owning_session_workspace_in_the_allowlist() {
    let registered = |root: &str| crate::daemon::RuntimeWorkspace {
        schema: 1,
        id: uuid::Uuid::new_v4(),
        name: "workspace".to_owned(),
        root: std::path::PathBuf::from(root),
        access: crate::daemon::WorkspaceAccess::WorkspaceWrite,
        approval_mode_configured: true,
        provider_profile: None,
        skills: Vec::new(),
        mcp_servers: Vec::new(),
        created_at: 0,
        updated_at: 0,
        active: true,
    };
    let allowed = vec![registered("/allowed"), registered("/also-allowed")];

    assert!(workspace_in_allowlist(
        &allowed,
        std::path::Path::new("/allowed")
    ));
    assert!(workspace_in_allowlist(
        &allowed,
        std::path::Path::new("/also-allowed")
    ));
    // A Turn whose Session lives outside the allowlist must not be
    // stoppable, even with a valid Turn id.
    assert!(!workspace_in_allowlist(
        &allowed,
        std::path::Path::new("/other-workspace")
    ));
    assert!(!workspace_in_allowlist(
        &[],
        std::path::Path::new("/allowed")
    ));
}

#[test]
fn resume_cursor_stays_inside_the_active_turn_event_window() {
    assert_eq!(bounded_resume_cursor(None, 10, 20), 10);
    assert_eq!(bounded_resume_cursor(Some(5), 10, 20), 10);
    assert_eq!(bounded_resume_cursor(Some(15), 10, 20), 15);
    assert_eq!(bounded_resume_cursor(Some(99), 10, 20), 20);
    assert_eq!(bounded_resume_cursor(Some(1), 30, 20), 30);
}

#[test]
fn resume_stream_query_rejects_client_selected_runtime_scope() {
    assert!(
        serde_json::from_value::<ResumeStreamQuery>(serde_json::json!({
            "after": 12,
            "language": "zh-CN"
        }))
        .is_ok()
    );
    for private_scope in ["workspace", "turn_id", "task_id", "agent_id"] {
        assert!(
            serde_json::from_value::<ResumeStreamQuery>(serde_json::json!({
                "after": 12,
                (private_scope): uuid::Uuid::new_v4()
            }))
            .is_err(),
            "resume query accepted client scope {private_scope}"
        );
    }
}

#[test]
fn runtime_action_bodies_reject_client_supplied_extra_scope() {
    assert!(
        serde_json::from_value::<WebWorkspaceAction>(serde_json::json!({
            "workspace": "/allowed",
            "agent_id": uuid::Uuid::new_v4()
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<WebAgentRetryAction>(serde_json::json!({
            "workspace": "/allowed",
            "model": "qwen3-max",
            "agent_id": uuid::Uuid::new_v4()
        }))
        .is_err()
    );
    let retry = serde_json::from_value::<WebAgentRetryAction>(serde_json::json!({
        "workspace": "/allowed",
        "model": "qwen3-max"
    }))
    .expect("valid retry action");
    assert_eq!(retry.model.as_deref(), Some("qwen3-max"));
    assert!(
        serde_json::from_value::<WebApprovalAction>(serde_json::json!({
            "workspace": "/allowed",
            "decision": "allow_once",
            "always_allow": true
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<WebAgentSpawnAction>(serde_json::json!({
            "workspace": "/allowed",
            "session_id": uuid::Uuid::new_v4(),
            "profile": "scout",
            "prompt": "inspect the repository",
            "workspace_root": "/attacker-selected"
        }))
        .is_err()
    );
}

#[test]
fn web_agent_spawn_accepts_only_bounded_read_only_profiles() {
    let session_id = uuid::Uuid::new_v4();
    let valid = serde_json::from_value::<WebAgentSpawnAction>(serde_json::json!({
        "workspace": "/allowed",
        "session_id": session_id,
        "profile": "reader",
        "prompt": "  read the architecture docs  ",
        "label": "  architecture reader  "
    }))
    .expect("valid spawn body");
    let (profile, prompt, label) = validate_agent_spawn(valid).expect("valid spawn action");
    assert_eq!(profile, "reader");
    assert_eq!(prompt, "read the architecture docs");
    assert_eq!(label.as_deref(), Some("architecture reader"));

    let judge = WebAgentSpawnAction {
        workspace: "/allowed".to_owned(),
        session_id,
        profile: "judge".to_owned(),
        prompt: "review the evidence".to_owned(),
        label: None,
    };
    assert!(validate_agent_spawn(judge).is_ok());

    // `deep` 不在这里了：它现在是档位别名，档位的准入由 Agent 层的票据
    // 把关，不归这条工种白名单管。
    for profile in [
        "implementer",
        "editor",
        "deep",
        "writer",
        "shell",
        "user/../editor",
    ] {
        let action = WebAgentSpawnAction {
            workspace: "/allowed".to_owned(),
            session_id,
            profile: profile.to_owned(),
            prompt: "do work".to_owned(),
            label: None,
        };
        assert!(validate_agent_spawn(action).is_err());
    }
    let empty_prompt = WebAgentSpawnAction {
        workspace: "/allowed".to_owned(),
        session_id,
        profile: "reader".to_owned(),
        prompt: "   ".to_owned(),
        label: None,
    };
    assert!(validate_agent_spawn(empty_prompt).is_err());
    let long_label = WebAgentSpawnAction {
        workspace: "/allowed".to_owned(),
        session_id,
        profile: "scout".to_owned(),
        prompt: "inspect".to_owned(),
        label: Some("x".repeat(MAX_AGENT_LABEL_CHARS + 1)),
    };
    assert!(validate_agent_spawn(long_label).is_err());
}

#[test]
fn runtime_event_metadata_and_payload_are_parsed_without_exposing_prefixes() {
    let task_id = uuid::Uuid::new_v4();
    let turn_id = uuid::Uuid::new_v4();
    let message = format!(
        "session_id={} turn_id={turn_id} task_id={task_id}",
        uuid::Uuid::new_v4()
    );
    assert_eq!(event_uuid(&message, "turn_id"), Some(turn_id));
    assert_eq!(event_uuid(&message, "task_id"), Some(task_id));

    let output = format!(
        "task_id={task_id} {}",
        serde_json::json!({"type":"assistant_text","text":"hello"})
    );
    let payload = runtime_output_payload(&output).unwrap();
    assert_eq!(payload["text"], "hello");
}

/// 下一句预测用的假 Provider：按脚本回答或失败，并数自己被问了几次。
struct ScriptedProvider {
    reply: Option<&'static str>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl willdeep_core::provider::Provider for ScriptedProvider {
    async fn complete(
        &self,
        _: &[willdeep_core::Message],
        _: &[willdeep_core::types::ToolDefinition],
    ) -> std::result::Result<willdeep_core::types::Completion, willdeep_core::provider::ProviderError>
    {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match self.reply {
            Some(text) => Ok(willdeep_core::types::Completion {
                content: text.to_owned(),
                ..Default::default()
            }),
            None => Err(willdeep_core::provider::ProviderError::InvalidResponse(
                "scripted failure".to_owned(),
            )),
        }
    }
}

fn scripted(
    reply: Option<&'static str>,
) -> (
    Arc<dyn willdeep_core::provider::Provider>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    (
        Arc::new(ScriptedProvider {
            reply,
            calls: calls.clone(),
        }),
        calls,
    )
}

fn finished_turn() -> Vec<willdeep_core::Message> {
    vec![
        willdeep_core::Message::user("把测试修好"),
        willdeep_core::Message::assistant("测试已全部通过。要不要我提交？", Vec::new()),
    ]
}

#[tokio::test]
async fn suggestion_comes_from_the_first_provider_that_answers() {
    let (failing, failing_calls) = scripted(None);
    let (answering, _) = scripted(Some("提交并合回 develop"));
    let suggestion =
        suggest_for_session(&finished_turn(), false, || Ok(vec![failing, answering])).await;
    assert_eq!(suggestion.as_deref(), Some("提交并合回 develop"));
    assert_eq!(failing_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn every_provider_failing_is_a_quiet_null() {
    let (first, _) = scripted(None);
    let (second, _) = scripted(None);
    let suggestion = suggest_for_session(&finished_turn(), false, || Ok(vec![first, second])).await;
    assert_eq!(suggestion, None);
    // 装不出 Provider 也一样安静。
    let suggestion = suggest_for_session(&finished_turn(), false, || {
        Err(anyhow::anyhow!("no provider configured"))
    })
    .await;
    assert_eq!(suggestion, None);
}

#[tokio::test]
async fn a_running_session_or_an_empty_payload_never_asks_a_provider() {
    let (provider, calls) = scripted(Some("继续"));
    let running = suggest_for_session(&finished_turn(), true, || Ok(vec![provider.clone()])).await;
    assert_eq!(running, None);
    let only_user = vec![willdeep_core::Message::user("你好")];
    let empty = suggest_for_session(&only_user, false, || Ok(vec![provider.clone()])).await;
    assert_eq!(empty, None);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

fn suggestion_state(tag: &str, config: &str) -> (Arc<WebState>, PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "willdeep-web-suggestion-{tag}-{}",
        uuid::Uuid::new_v4()
    ));
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let config_path = root.join("config.toml");
    std::fs::write(&config_path, config).unwrap();
    let state = Arc::new(WebState {
        config_path,
        integration_default: false,
        profile: None,
        workspaces: Arc::new(std::sync::RwLock::new(Vec::new())),
        home,
        language: Language::default(),
        harness_slots: Arc::new(Semaphore::new(1)),
        settings_writable: false,
        settings_write_lock: Mutex::new(()),
        config_tools: tokio::sync::OnceCell::new(),
        session_workspaces: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        intake: None,
    });
    (state, root)
}

fn tree_snapshot(root: &std::path::Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let mut entries = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let modified = entry.metadata().unwrap().modified().unwrap();
            if path.is_dir() {
                pending.push(path.clone());
            }
            entries.push((path, modified));
        }
    }
    entries.sort();
    entries
}

/// Web 建议的反馈只认服务端发出去的 id：原文与停留时长取服务端记下的，
/// 发送的「原样 / 改过 / 重写」由服务端判定；对不上号、未知信号、
/// 别的会话冒用 id 都静默丢弃；结局之后 id 作废，重复上报不再记。
#[test]
fn suggestion_feedback_trusts_only_server_issued_suggestions() {
    let home = std::env::temp_dir().join(format!("willdeep-web-feedback-{}", uuid::Uuid::new_v4()));
    let settings = crate::config::FeedbackSettings::default();
    let session = uuid::Uuid::new_v4();
    let id = issue_suggestion(session, "run the tests");
    let report =
        |session_id: uuid::Uuid, suggestion_id: uuid::Uuid, signal: &str, sent: Option<&str>| {
            apply_suggestion_feedback(
                &home,
                &settings,
                session_id,
                &SuggestionFeedbackRequest {
                    suggestion_id,
                    signal: signal.to_owned(),
                    sent: sent.map(str::to_owned),
                },
            );
        };
    report(session, id, "shown", None);
    report(uuid::Uuid::new_v4(), id, "dismissed", None);
    report(session, uuid::Uuid::new_v4(), "accepted", None);
    report(session, id, "made_up", None);
    report(session, id, "accepted", None);
    report(session, id, "sent", Some("run the tests please"));
    report(session, id, "sent", Some("run the tests"));

    let dir = willdeep_core::feedback::feedback_dir(&home);
    assert!(willdeep_core::feedback::shared_sink(&dir).flush(Duration::from_secs(2)));
    let mut rows = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        rows.extend(
            text.lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()),
        );
    }
    let signals: Vec<&str> = rows
        .iter()
        .map(|row| row["signal"].as_str().unwrap())
        .collect();
    assert_eq!(
        signals,
        [
            "suggestion_shown",
            "suggestion_accepted",
            "suggestion_sent_edited"
        ],
        "{rows:?}"
    );
    assert!(rows.iter().all(|row| row["client"] == "web"
        && row["suggestion_id"] == id.to_string()
        && row["text_len"] == 13
        && row["text"].is_null()));
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn the_endpoint_answers_null_with_200_and_writes_nothing_when_switched_off() {
    let (state, root) = suggestion_state("off", "[agent]\ninput_suggestions = false\n");
    let before = tree_snapshot(&root);
    let turn_id = uuid::Uuid::new_v4();
    let Json(response) = input_suggestion(
        State(state),
        Path(uuid::Uuid::new_v4()),
        Json(InputSuggestionRequest {
            turn_id: Some(turn_id),
        }),
    )
    .await;
    assert_eq!(response.suggestion, None);
    assert_eq!(response.turn_id, Some(turn_id), "turn_id 原样带回");
    assert_eq!(tree_snapshot(&root), before, "预测不落盘");
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn an_unknown_session_is_null_not_an_error_and_writes_nothing() {
    let (state, root) = suggestion_state("unknown", "");
    let before = tree_snapshot(&root);
    let Json(response) = input_suggestion(
        State(state),
        Path(uuid::Uuid::new_v4()),
        Json(InputSuggestionRequest { turn_id: None }),
    )
    .await;
    assert_eq!(response.suggestion, None);
    assert_eq!(tree_snapshot(&root), before, "预测不落盘");
    let _ = std::fs::remove_dir_all(root);
}

fn mcp_headers(token: Option<&str>) -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    if let Some(token) = token {
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
    }
    headers
}

async fn mcp_post(
    home: &std::path::Path,
    token: Option<&str>,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let response = crate::daemon::mcp_server::handle(
        State(suggestion_state_at(home)),
        mcp_headers(token),
        axum::body::Bytes::from(body.to_owned()),
    )
    .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, body)
}

fn suggestion_state_at(home: &std::path::Path) -> Arc<WebState> {
    Arc::new(WebState {
        config_path: home.join("config.toml"),
        integration_default: false,
        profile: None,
        workspaces: Arc::new(std::sync::RwLock::new(Vec::new())),
        home: home.to_path_buf(),
        language: Language::default(),
        harness_slots: Arc::new(Semaphore::new(1)),
        settings_writable: false,
        settings_write_lock: Mutex::new(()),
        config_tools: tokio::sync::OnceCell::new(),
        session_workspaces: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        intake: None,
    })
}

#[tokio::test]
async fn the_mcp_endpoint_rejects_missing_and_unknown_tokens() {
    let home = std::env::temp_dir().join(format!("willdeep-mcp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let (status, _) = mcp_post(&home, None, r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = mcp_post(
        &home,
        Some("wdm_nope"),
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn the_mcp_endpoint_initializes_and_lists_read_only_tools() {
    let home = std::env::temp_dir().join(format!("willdeep-mcp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let (_, secret) = crate::daemon::mcp_tokens::issue(&home, "claude").unwrap();

    let (status, body) = mcp_post(
        &home,
        Some(&secret),
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["result"]["serverInfo"]["name"], "willdeep");

    let (_, listed) = mcp_post(
        &home,
        Some(&secret),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
    )
    .await;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["daemon_status", "list_sessions", "list_tasks"]);

    // 未知工具是调用方的错误，不是传输层的错误。
    let (_, called) = mcp_post(
        &home,
        Some(&secret),
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"rm -rf"}}"#,
    )
    .await;
    assert_eq!(called["error"]["code"], -32602);
    let _ = std::fs::remove_dir_all(&home);
}

#[tokio::test]
async fn remote_web_cannot_revoke_task_grants_or_probe_for_sessions() {
    let (state, root) = suggestion_state("task-grants", "");
    let before = tree_snapshot(&root);
    let error = revoke_session_task_grants(
        State(state),
        Path(uuid::Uuid::new_v4()),
        Json(serde_json::json!({})),
    )
    .await
    .unwrap_err();
    assert_eq!(error.into_response().status(), StatusCode::FORBIDDEN);
    assert_eq!(tree_snapshot(&root), before);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn session_approval_mode_refuses_read_only_and_unconfirmed_full_access() {
    use crate::daemon::WorkspaceAccess;

    // 只读工作区是硬上限：会话档位越不过它，所以直接拒绝，而不是收下再压回。
    assert_eq!(
        check_session_approval_mode(WorkspaceAccess::ReadOnly, WorkspaceAccess::FullAccess, true),
        Err(ApprovalModeRejection::ReadOnlyWorkspace)
    );
    // `read_only` 本身是工作区策略，不在会话可选的四档里。
    assert_eq!(
        check_session_approval_mode(WorkspaceAccess::Smart, WorkspaceAccess::ReadOnly, true),
        Err(ApprovalModeRejection::ReadOnlyIsWorkspacePolicy)
    );
    // 升到完全访问要在请求里显式确认：插件页面也会走同一个接口。
    assert_eq!(
        check_session_approval_mode(WorkspaceAccess::Smart, WorkspaceAccess::FullAccess, false),
        Err(ApprovalModeRejection::FullAccessNeedsConfirmation)
    );
    for mode in [
        WorkspaceAccess::Strict,
        WorkspaceAccess::Smart,
        WorkspaceAccess::WorkspaceWrite,
    ] {
        assert_eq!(
            check_session_approval_mode(WorkspaceAccess::Smart, mode, false),
            Ok(())
        );
    }
    assert_eq!(
        check_session_approval_mode(WorkspaceAccess::Smart, WorkspaceAccess::FullAccess, true),
        Ok(())
    );
}

#[test]
fn model_picker_includes_external_provider_without_persisting_it() {
    let contents = "version = 1\ndefault_provider = 'native'\n[providers.native]\nprovider = 'openai-compatible'\napi_base = 'http://127.0.0.1:1/v1'\napi_key = 'test-only'\nmodel = 'native/model'\n";
    let file: crate::config::ConfigFile = toml::from_str(contents).unwrap();
    let mut settings =
        crate::model_routing::from_config(&file, crate::model_routing::revision(contents), None)
            .unwrap();
    let providers = std::collections::BTreeMap::from([(
        crate::magpie_integration::PROFILE_ID.into(),
        crate::config::ProviderProfile {
            provider: Some("openai-compatible".into()),
            model: Some("  mock/model-a  ".into()),
            ..Default::default()
        },
    )]);
    merge_provider_options(&mut settings, &providers);
    merge_provider_options(&mut settings, &providers);
    assert_eq!(settings.providers.len(), 2);
    assert_eq!(settings.default_provider, "native");
    assert_eq!(settings.root_model, "native/model");
    assert_eq!(
        settings
            .providers
            .iter()
            .find(|p| p.id == crate::magpie_integration::PROFILE_ID)
            .unwrap()
            .model,
        "  mock/model-a  "
    );
    assert!(
        !file
            .providers
            .contains_key(crate::magpie_integration::PROFILE_ID)
    );
    let root = std::env::temp_dir().join(format!("picker-external-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("config.toml");
    crate::model_routing::write_private_atomic(&path, contents.as_bytes()).unwrap();
    let mut update = settings.to_update();
    update.default_provider = crate::magpie_integration::PROFILE_ID.into();
    let error = crate::model_routing::save(&path, None, &update).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unknown or unsupported default provider profile")
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
    std::fs::remove_dir_all(root).unwrap();
}

/// 新会话默认模型的取法与选择器列的是同一份配置：Web 服务指定了 Profile 就用它，
/// 没指定就用默认 Provider；两者都没有模型时宁可返回空，也不猜一个。
#[test]
fn the_default_model_follows_the_web_profile_then_the_default_provider() {
    use crate::model_routing::{ModelProviderOption, ModelRoutingSettings};

    let settings = |default: &str, override_profile: Option<&str>| ModelRoutingSettings {
        revision: "r1".to_owned(),
        default_provider: default.to_owned(),
        active_provider_override: override_profile.map(str::to_owned),
        root_model: "root-model".to_owned(),
        small_model_routing: true,
        auto_dispatch_read_only: true,
        max_deep_calls_per_harness: 1,
        providers: vec![
            ModelProviderOption {
                id: "main".to_owned(),
                provider: "some-im".to_owned(),
                model: "glm-5".to_owned(),
            },
            ModelProviderOption {
                id: "review".to_owned(),
                provider: "some-im".to_owned(),
                model: "deepseek-v4-flash".to_owned(),
            },
            ModelProviderOption {
                id: "empty".to_owned(),
                provider: "openai-compatible".to_owned(),
                model: String::new(),
            },
        ],
        profiles: Vec::new(),
        tiers: Vec::new(),
    };

    // 没指定 Profile：用默认 Provider 的模型。
    assert_eq!(
        resolve_default_model(&settings("main", None), None),
        Some(("main".to_owned(), "glm-5".to_owned()))
    );
    // Web 以另一个 Profile 启动：跟它走，而不是默认 Provider。
    assert_eq!(
        resolve_default_model(&settings("main", Some("review")), None),
        Some(("review".to_owned(), "deepseek-v4-flash".to_owned()))
    );
    // 工作区显式指定的 Profile 优先于启动参数。
    assert_eq!(
        resolve_default_model(&settings("main", Some("review")), Some("main")),
        Some(("main".to_owned(), "glm-5".to_owned()))
    );
    // 选中的档案没写模型：不拿空串冒充模型，交给上层回落。
    assert_eq!(
        resolve_default_model(&settings("main", None), Some("empty")),
        None
    );
}

/// 模型名与 Provider 名要在进会话之前挡掉脏值，否则它们会一路写进档案。
#[test]
fn model_and_provider_names_are_validated_before_they_reach_the_session() {
    assert!(validate_model_name("glm-5").is_ok());
    assert!(validate_model_name("  ").is_err());
    assert!(validate_model_name(&"x".repeat(257)).is_err());
    assert!(validate_model_name("a\nb").is_err());
    assert!(validate_provider_id("some-im").is_ok());
    assert!(validate_provider_id("").is_err());
    assert!(validate_provider_id("a\u{0}b").is_err());
}
