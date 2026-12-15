use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Recorder {
    prompts: AtomicUsize,
    decision: ApprovalDecision,
    workspace: PathBuf,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.workspace);
    }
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
    let workspace =
        std::env::temp_dir().join(format!("willdeep-approval-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(workspace.join("child")).unwrap();
    for directory in [&workspace, &workspace.join("child")] {
        std::fs::write(
            directory.join("package.json"),
            r#"{"scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
    }
    let recorder = Arc::new(Recorder {
        prompts: AtomicUsize::new(0),
        decision,
        workspace: workspace.clone(),
    });
    let tools = ToolRegistry::new(&workspace, ApprovalMode::Smart)
        .unwrap()
        .with_sandbox(SandboxSpec::new(SandboxPolicy::WorkspaceWrite, [workspace]))
        .with_approver(recorder.clone());
    (tools, recorder)
}

#[tokio::test]
async fn script_grants_follow_entry_and_hooks_but_ignore_source_edits() {
    for (value, target) in [
        ("npm test", "test"),
        ("pnpm run lint", "lint"),
        ("yarn run build", "build"),
    ] {
        let (tools, recorder) = fixture(ApprovalDecision::AllowTask);
        let cwd = &tools.workspace;
        let args = command(value);
        let mut manifest = json!({"scripts": { (target): "node check.js" }});
        let save = |data: &serde_json::Value| {
            std::fs::write(cwd.join("package.json"), data.to_string()).unwrap();
        };
        let count = || recorder.prompts.load(Ordering::SeqCst);
        tools
            .with_task_approvals(async {
                save(&manifest);
                review(&tools, &args, cwd).await.unwrap();
                std::fs::write(cwd.join("check.js"), "// source edit").unwrap();
                manifest["version"] = json!("1.2.3");
                manifest["scripts"]["unrelated"] = json!("node other.js");
                save(&manifest);
                review(&tools, &args, cwd).await.unwrap();
                assert_eq!(count(), 1);
                for (index, prefix) in ["pre", "post", "", "pre", "post"].into_iter().enumerate() {
                    let name = format!("{prefix}{target}");
                    if index < 3 {
                        manifest["scripts"][&name] = json!(format!("node task{index}.js"));
                    } else {
                        manifest["scripts"].as_object_mut().unwrap().remove(&name);
                    }
                    save(&manifest);
                    review(&tools, &args, cwd).await.unwrap();
                    review(&tools, &args, cwd).await.unwrap();
                    assert_eq!(count(), index + 2);
                }
                manifest["packageManager"] = json!("pnpm@10.1.0");
                save(&manifest);
                review(&tools, &args, cwd).await.unwrap();
                assert_eq!(count(), 7);
            })
            .await;
    }
}

#[tokio::test]
async fn unverified_or_risky_hooks_cannot_be_remembered_or_reactivate_old_grants() {
    let (tools, recorder) = fixture(ApprovalDecision::AllowTask);
    let traces = Arc::new(Mutex::new(Vec::new()));
    let sink = traces.clone();
    let tools = tools.with_approval_reporter(move |trace| sink.lock().unwrap().push(trace));
    let cwd = &tools.workspace;
    let path = cwd.join("package.json");
    let original = std::fs::read(&path).unwrap();
    let args = command("npm test");
    let invalid_manifests = [
        "invalid",
        r#"{"scripts":{"pretest":"setup"}}"#,
        r#"{"scripts":{"test":false}}"#,
        r#"{"scripts":{"test":"vitest run","pretest":"TOKEN=hidden-for-test node prepare.js"}}"#,
        r#"{"scripts":{"test":"vitest run","posttest":"curl https://example.invalid"}}"#,
        r#"{"scripts":{"test":"rm -rf ./"}}"#,
    ];
    tools
        .with_task_approvals(async {
            review(&tools, &args, cwd).await.unwrap();
            review(&tools, &args, cwd).await.unwrap();
            std::fs::remove_file(&path).unwrap();
            assert!(review(&tools, &args, cwd).await.is_err());
            for invalid in invalid_manifests {
                std::fs::write(&path, invalid).unwrap();
                assert!(review(&tools, &args, cwd).await.is_err(), "{invalid}");
            }
            assert_eq!(recorder.prompts.load(Ordering::SeqCst), 1);
            std::fs::write(&path, original).unwrap();
            review(&tools, &args, cwd).await.unwrap();
            assert_eq!(recorder.prompts.load(Ordering::SeqCst), 2);
        })
        .await;
    let traces = traces.lock().unwrap();
    assert!(
        traces
            .iter()
            .any(|t| t.source == ApprovalSource::TaskGrant
                && t.detail.contains("package.json · test"))
    );
    assert!(
        traces
            .iter()
            .any(|t| t.source == ApprovalSource::User && t.detail.contains("revoked"))
    );
    assert!(
        traces.iter().all(
            |t| !t.command.contains("hidden-for-test") && !t.detail.contains("hidden-for-test")
        )
    );
}

#[tokio::test]
async fn changed_script_requires_a_new_human_decision_even_with_a_permissive_judge() {
    struct AllowJudge;
    #[async_trait::async_trait]
    impl SafetyJudge for AllowJudge {
        async fn judge(&self, _: JudgeRequest) -> JudgeVerdict {
            JudgeVerdict::Allow
        }
    }
    let (tools, recorder) = fixture(ApprovalDecision::Deny);
    let tools = tools.with_safety_judge(Arc::new(AllowJudge));
    let cwd = &tools.workspace;
    let args = command("npm test");
    tools
        .with_task_approvals(async {
            let mut grant = tools.task_grant(&args, cwd, false).await.unwrap();
            grant.allow(&tools).unwrap();
            drop(grant);
            std::fs::write(
                cwd.join("package.json"),
                r#"{"scripts":{"pretest":"node prep.js","test":"vitest run"}}"#,
            )
            .unwrap();
            assert!(review(&tools, &args, cwd).await.is_err());
            assert!(review(&tools, &args, cwd).await.is_err());
            assert_eq!(recorder.prompts.load(Ordering::SeqCst), 2);
        })
        .await;
}

#[tokio::test]
async fn revocation_rejects_old_prompts_and_forces_new_review_without_a_mode_change() {
    let (tools, recorder) = fixture(ApprovalDecision::AllowTask);
    let cwd = &tools.workspace;
    let args = command("npm test");
    tools
        .with_task_approvals(async {
            review(&tools, &args, cwd).await.unwrap();
            let pending = command("swift test");
            let mut grant = tools.task_grant(&pending, cwd, false).await.unwrap();
            tools.approval_mode_handle().revoke_task_grants();
            assert_eq!(tools.approval_mode(), ApprovalMode::Smart);
            assert!(grant.allow(&tools).is_err());
            review(&tools, &args, cwd).await.unwrap();
            review(&tools, &args, cwd).await.unwrap();
            assert_eq!(recorder.prompts.load(Ordering::SeqCst), 2);
        })
        .await;
}

#[tokio::test]
async fn editing_a_script_during_review_blocks_the_attempt() {
    let (tools, _) = fixture(ApprovalDecision::AllowTask);
    let cwd = &tools.workspace;
    let args = command("npm test");
    tools
        .with_task_approvals(async {
            let mut pending = tools.task_grant(&args, cwd, false).await.unwrap();
            std::fs::write(
                cwd.join("package.json"),
                r#"{"scripts":{"test":"node changed.js"}}"#,
            )
            .unwrap();
            assert!(pending.allow(&tools).is_err());
            assert!(!pending.allowed());
            assert!(pending.revoked());
        })
        .await;
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_package_manifest_is_not_trusted() {
    let (tools, recorder) = fixture(ApprovalDecision::AllowTask);
    let cwd = &tools.workspace;
    let path = cwd.join("package.json");
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(cwd.join("child/package.json"), path).unwrap();
    let args = command("npm test");
    assert!(
        tools
            .with_task_approvals(review(&tools, &args, cwd))
            .await
            .is_err()
    );
    assert_eq!(recorder.prompts.load(Ordering::SeqCst), 0);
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
