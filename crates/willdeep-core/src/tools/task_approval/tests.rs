use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Recorder {
    prompts: AtomicUsize,
    decision: ApprovalDecision,
}

#[async_trait::async_trait]
impl Approver for Recorder {
    async fn approve(&self, _: &str, _: bool) -> ApprovalDecision {
        self.decision
    }

    async fn approve_with_scope(&self, _: &str, _: bool, _: bool, task: bool) -> ApprovalDecision {
        if task {
            self.prompts.fetch_add(1, Ordering::SeqCst);
        }
        // Let another simultaneous check reach the same slot before resolving.
        tokio::task::yield_now().await;
        self.decision
    }
}

fn fixture(decision: ApprovalDecision) -> (ToolRegistry, Arc<Recorder>) {
    let recorder = Arc::new(Recorder {
        prompts: AtomicUsize::new(0),
        decision,
    });
    let workspace = std::env::temp_dir();
    let tools = ToolRegistry::new(&workspace, ApprovalMode::Smart)
        .unwrap()
        .with_sandbox(SandboxSpec::new(SandboxPolicy::WorkspaceWrite, [workspace]))
        .with_approver(recorder.clone());
    (tools, recorder)
}

fn command(value: &str) -> CommandArgs {
    serde_json::from_value(serde_json::json!({ "command": value })).unwrap()
}

// Exercise the policy on hosts without a sandbox too. Never spawn a command.
async fn review(tools: &ToolRegistry, args: &CommandArgs, cwd: &Path) -> Result<(), ToolError> {
    let mut task = tools
        .task_grant(args, cwd, false)
        .await
        .expect("scoped check");
    tools
        .gate_scoped_command(&args.command, &args.command, cwd, Some(&mut task))
        .await
}

#[test]
fn only_bounded_local_checks_can_be_reused() {
    for value in [
        "npm test",
        "pnpm run lint",
        "python3 -m pytest -q tests/unit.py",
        "swift test",
    ] {
        assert!(local_check(value), "{value}");
    }
    for value in [
        "curl example.org",
        "git push",
        "npm publish",
        "npm run deploy",
        "npm install",
        "npm test && npm publish",
        "npm test\n",
        "python3 -c pass",
        "pytest --collect-only",
        "pytest tests/../secret",
        "pytest tests/test_token.py",
        "pytest /tmp/test_x",
        "pytest tests/.env",
        "pytest test_$(id)",
        "env",
        "rm -rf .",
        "npm test -- --watch",
    ] {
        assert!(!local_check(value), "{value}");
    }
}

#[tokio::test]
async fn task_approval_is_exact_single_flight_and_run_local() {
    let (tools, recorder) = fixture(ApprovalDecision::AllowTask);
    let (other, _) = fixture(ApprovalDecision::AllowTask);
    let cwd = &tools.workspace;
    let args = command("npm test");
    let count = || recorder.prompts.load(Ordering::SeqCst);
    tools
        .with_task_approvals(async {
            let (a, b) = tokio::join!(review(&tools, &args, cwd), review(&tools, &args, cwd));
            a.unwrap();
            b.unwrap();
            assert_eq!(count(), 1);
            assert!(other.task_grant(&args, cwd, false).await.is_none());
            review(&tools, &args, &cwd.join("child")).await.unwrap();
            review(&tools, &command("npm  test"), cwd).await.unwrap();
            let mut changed = command("npm test");
            changed.timeout_seconds = Some(30);
            review(&tools, &changed, cwd).await.unwrap();
            assert_eq!(count(), 4);
            let mode = tools.approval_mode_handle();
            mode.set(ApprovalMode::Strict);
            assert!(tools.task_grant(&args, cwd, false).await.is_none());
            mode.set(ApprovalMode::Smart);
            review(&tools, &args, cwd).await.unwrap();
            assert_eq!(count(), 5);
        })
        .await;
    assert!(tools.always_allowed.lock().unwrap().is_empty());
    assert!(tools.task_grant(&args, cwd, false).await.is_none());
    tools
        .with_task_approvals(review(&tools, &args, cwd))
        .await
        .unwrap();
    assert_eq!(count(), 6);
}

#[tokio::test]
async fn only_an_explicit_task_choice_suppresses_later_prompts() {
    for decision in [ApprovalDecision::Deny, ApprovalDecision::AllowOnce] {
        let (tools, recorder) = fixture(decision);
        tools
            .with_task_approvals(async {
                for _ in 0..2 {
                    let result = review(&tools, &command("npm test"), &tools.workspace).await;
                    assert_eq!(result.is_ok(), decision == ApprovalDecision::AllowOnce);
                }
            })
            .await;
        assert_eq!(recorder.prompts.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn unsupported_scopes_and_forged_task_choices_are_rejected() {
    let (tools, _) = fixture(ApprovalDecision::AllowTask);
    let cwd = &tools.workspace;
    tools
        .with_task_approvals(async {
            let mut args = command("npm test");
            assert!(tools.task_grant(&args, cwd, true).await.is_none());
            args.preview = true;
            assert!(tools.task_grant(&args, cwd, false).await.is_none());
            args.preview = false;
            args.network = Some(true);
            assert!(tools.task_grant(&args, cwd, false).await.is_none());
            assert!(
                tools
                    .require_approval("send document", false)
                    .await
                    .is_err()
            );
            assert!(
                tools
                    .require_rememberable_approval("call MCP", "mcp:demo".into())
                    .await
                    .is_err()
            );
            args.network = None;
            let fence = tools.gate_run_command(&args, "npm test", cwd, false).await;
            if crate::sandbox::available() {
                assert!(!fence.unwrap().allows_network());
            } else {
                assert!(fence.is_err());
            }
        })
        .await;
}

struct CheckDirectory;

#[async_trait::async_trait]
impl SafetyJudge for CheckDirectory {
    async fn judge(&self, request: JudgeRequest) -> JudgeVerdict {
        let excerpt = request.task_context.chars().take(600).collect::<String>();
        assert!(excerpt.contains("nested-project"));
        JudgeVerdict::Allow
    }
}

#[tokio::test]
async fn long_user_task_cannot_displace_the_command_directory_in_judge_excerpt() {
    let (tools, _) = fixture(ApprovalDecision::Deny);
    let tools = tools.with_safety_judge(Arc::new(CheckDirectory));
    tools.set_task_context(&"long task ".repeat(100));
    tools
        .gate_command_at(
            "npm test",
            "npm test",
            &tools.workspace.join("nested-project"),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn inline_credentials_never_reach_the_safety_judge_or_task_grants() {
    struct NeverReview;
    #[async_trait::async_trait]
    impl SafetyJudge for NeverReview {
        async fn judge(&self, _: JudgeRequest) -> JudgeVerdict {
            panic!("sensitive command reached the AI judge")
        }
    }

    let (tools, recorder) = fixture(ApprovalDecision::AllowOnce);
    let tools = tools.with_safety_judge(Arc::new(NeverReview));
    let sensitive = "API_KEY=placeholder-for-test npm test";
    tools
        .with_task_approvals(async {
            assert!(
                tools
                    .task_grant(&command(sensitive), &tools.workspace, false)
                    .await
                    .is_none()
            );
            tools
                .gate_command_at(sensitive, sensitive, &tools.workspace)
                .await
                .unwrap();
        })
        .await;
    assert_eq!(recorder.prompts.load(Ordering::SeqCst), 0);
    assert!(tools.always_allowed.lock().unwrap().is_empty());
}
