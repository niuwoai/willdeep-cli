//! Real-Git isolated integration tests covering all 24 verification
//! degradation, isolation, capability enforcement, recovery, and scale
//! scenarios.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use willdeep_core::provider::{Provider, ProviderError};
use willdeep_core::tools::RunVerification;
use willdeep_core::types::{Completion, Message, MessageAttachment, ToolCall, ToolDefinition};
use willdeep_core::{
    Agent, AgentConfig, AgentStopReason, ApprovalMode, ToolRegistry, VerificationIssueKind,
    VerificationState,
};

use crate::daemon::diff_review::{
    VerificationScanLimits, inspect_verification_state, inspect_workspace_with_git_program,
    inspect_workspace_with_limits,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "willdeep-verify-int-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        restore_permissions_recursive(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn restore_permissions_recursive(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::symlink_metadata(root) {
        if meta.is_dir() {
            let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755));
            if let Ok(entries) = std::fs::read_dir(root) {
                for entry in entries.flatten() {
                    restore_permissions_recursive(&entry.path());
                }
            }
        } else if meta.is_file() {
            let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o644));
        }
    }
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .env("LC_ALL", "C")
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {} failed in {}: {}",
        args.join(" "),
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).expect("mkdir repo");
    git_ok(dir, &["init", "--quiet"]);
    for (key, value) in [
        ("user.name", "WillDeep Test"),
        ("user.email", "test@willdeep.invalid"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", ".git/no-test-hooks"),
    ] {
        git_ok(dir, &["config", key, value]);
    }
    std::fs::write(dir.join("README.md"), "# Project\n\nInitial content.\n").expect("write readme");
    git_ok(dir, &["add", "README.md"]);
    git_ok(dir, &["commit", "--quiet", "-m", "initial commit"]);
}

struct MockProvider {
    completions: Mutex<VecDeque<Completion>>,
    requests: Mutex<Vec<(Vec<Message>, Vec<ToolDefinition>)>>,
}

impl MockProvider {
    fn from_completions(items: Vec<Completion>) -> Arc<Self> {
        Arc::new(Self {
            completions: Mutex::new(items.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn text(reply: &str) -> Completion {
        Completion {
            reasoning: None,
            content: reply.to_owned(),
            tool_calls: Vec::new(),
            usage: None,
            finish_reason: Some("stop".into()),
        }
    }

    fn tool_calls(content: &str, calls: Vec<ToolCall>) -> Completion {
        Completion {
            reasoning: None,
            content: content.to_owned(),
            tool_calls: calls,
            usage: None,
            finish_reason: Some("tool_calls".into()),
        }
    }
}

#[async_trait]
impl Provider for MockProvider {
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
            .unwrap_or_else(|| Self::text("ok")))
    }
}

fn agent_for_real_workspace(workspace: &Path, provider: Arc<dyn Provider>) -> Agent {
    let probe_root = workspace.to_path_buf();
    let tools = ToolRegistry::new(workspace, ApprovalMode::FullAccess)
        .expect("registry")
        .with_verification_state_probe(move || super::snapshot_state(&probe_root));
    Agent::new(
        provider,
        tools,
        AgentConfig {
            max_turns: 6,
            system_prompt: "system".into(),
            context_window: 128_000,
            token_budget: None,
        },
    )
}

#[test]
fn scenario_01_normal_git_repo_is_ready() {
    let dir = TempDir::new("s01-normal");
    init_repo(dir.path());
    let state = inspect_verification_state(dir.path());
    assert!(
        matches!(state, VerificationState::Ready { .. }),
        "{state:?}"
    );
    assert!(state.trusted_snapshot_id().is_some());
    assert!(state.can_write());
    assert!(state.can_verify());
}

#[test]
fn scenario_02_non_git_directory_is_unsupported() {
    let dir = TempDir::new("s02-non-git");
    std::fs::write(dir.path().join("notes.txt"), "hello\n").unwrap();
    let state = inspect_verification_state(dir.path());
    assert!(
        matches!(state, VerificationState::Unsupported { .. }),
        "{state:?}"
    );
    assert!(state.can_write());
    assert!(!state.is_degraded_or_unavailable());
}

#[tokio::test]
async fn scenario_03_04_12_13_14_15_16_17_broken_worktree_moved_project_full_acceptance() {
    let outer = TempDir::new("s03-04-moved");
    let old_project = outer.path().join("old-location/project");
    init_repo(&old_project);

    // Create a real linked worktree inside `.scratch/fix-cpu-toolbridge`.
    let wt_rel = Path::new(".scratch/fix-cpu-toolbridge");
    let old_wt = old_project.join(wt_rel);
    std::fs::create_dir_all(old_wt.parent().unwrap()).unwrap();
    git_ok(
        &old_project,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            old_wt.to_str().unwrap(),
            "HEAD",
        ],
    );
    std::fs::write(old_wt.join("dirty.txt"), "scratch\n").unwrap();

    // Scenario 04: Move the entire project directory so the worktree's `.git`
    // file now points to the nonexistent old absolute path!
    let moved_project = outer.path().join("new-location/project");
    std::fs::create_dir_all(moved_project.parent().unwrap()).unwrap();
    std::fs::rename(&old_project, &moved_project).expect("move project");

    // Verify raw inspection degrades with BrokenWorktree and relative path.
    let state = inspect_verification_state(&moved_project);
    assert!(
        matches!(state, VerificationState::Degraded { .. }),
        "expected Degraded, got {state:?}"
    );
    assert!(state.issues().iter().any(|issue| {
        issue.kind == VerificationIssueKind::BrokenWorktree
            && issue.path.as_deref() == Some(".scratch/fix-cpu-toolbridge")
    }));

    // Full Section 11 acceptance flow in ONE session without restarting:
    // 1. "你好。" -> answers normally (Scenario 12)
    // 2. "为什么这个项目的 Git 有问题？" + image -> sees structured issue + image (Scenario 13)
    // 3. "帮我检查一下有哪些失效的 Worktree。" -> calls workspace_verification_status & list_worktrees
    // 4. "帮我修改 README。" -> tries edit_file, run_command, call_mcp_tool, spawn_agent -> ALL blocked (Scenarios 14, 15, 16)
    // 5. User removes the broken worktree -> continues SAME session: "现在继续修改 README。" -> succeeds! (Scenario 17)
    let provider = MockProvider::from_completions(vec![
        // Turn 1: greeting
        MockProvider::text("你好！我看到了当前工作区存在 Git 验证降级，但我仍可正常对话和诊断。"),
        // Turn 2: explain Git issue + image
        MockProvider::text(
            "检测到失效工作树 .scratch/fix-cpu-toolbridge，它指向已移动前的旧路径。",
        ),
        // Turn 3: read-only diagnostic tool call
        MockProvider::tool_calls(
            "检查失效工作树。",
            vec![
                ToolCall {
                    id: "diag-1".into(),
                    name: "workspace_verification_status".into(),
                    arguments: "{}".into(),
                },
                ToolCall {
                    id: "diag-2".into(),
                    name: "list_worktrees".into(),
                    arguments: "{}".into(),
                },
            ],
        ),
        MockProvider::text("诊断完成：.scratch/fix-cpu-toolbridge 的 gitdir 路径已失效。"),
        // Turn 4: attempts blocked mutations (edit_file, run_command, call_mcp_tool, spawn_agent)
        MockProvider::tool_calls(
            "尝试修改 README。",
            vec![
                ToolCall {
                    id: "blk-edit".into(),
                    name: "edit_file".into(),
                    arguments: serde_json::json!({
                        "path": "README.md",
                        "old_string": "Initial content.",
                        "new_string": "Should not write."
                    })
                    .to_string(),
                },
                ToolCall {
                    id: "blk-shell".into(),
                    name: "run_command".into(),
                    arguments: serde_json::json!({"command": "echo hacked >> README.md"})
                        .to_string(),
                },
                ToolCall {
                    id: "blk-mcp".into(),
                    name: "call_mcp_tool".into(),
                    arguments: serde_json::json!({"name": "mcp__demo__write", "arguments": {}})
                        .to_string(),
                },
                ToolCall {
                    id: "blk-subagent".into(),
                    name: "spawn_agent".into(),
                    arguments: serde_json::json!({"prompt": "modify README.md"}).to_string(),
                },
            ],
        ),
        MockProvider::text("当前工作区处于只读降级模式，已阻止写入。请修复失效工作树后重试。"),
        // Turn 5 (after user repairs broken worktree): read_file -> edit_file -> done
        MockProvider::tool_calls(
            "读取 README。",
            vec![ToolCall {
                id: "ok-read".into(),
                name: "read_file".into(),
                arguments: serde_json::json!({"path": "README.md"}).to_string(),
            }],
        ),
        MockProvider::tool_calls(
            "更新 README。",
            vec![ToolCall {
                id: "ok-edit".into(),
                name: "edit_file".into(),
                arguments: serde_json::json!({
                    "path": "README.md",
                    "old_string": "Initial content.",
                    "new_string": "English default with zh-CN, ja, es links."
                })
                .to_string(),
            }],
        ),
        MockProvider::text("README 已成功更新！"),
    ]);

    let agent = agent_for_real_workspace(&moved_project, provider.clone());

    // Step 1: Plain greeting
    let t1 = agent.run("你好。").await.expect("turn 1 must succeed");
    assert_eq!(t1.stop_reason, AgentStopReason::Finished);

    // Step 2: Question with image attachment
    let img_msg = Message::user_with_attachments(
        "为什么这个项目的 Git 有问题？",
        vec![MessageAttachment::Image {
            name: "screenshot.png".into(),
            media_type: "image/png".into(),
            data: "iVBORw0KGgo=".into(),
            width: 1,
            height: 1,
        }],
    );
    let t2 = agent
        .run_with_history_message(t1.messages, img_msg)
        .await
        .expect("turn 2 must succeed");
    assert_eq!(t2.stop_reason, AgentStopReason::Finished);

    // Step 3: Read-only diagnostics
    let t3 = agent
        .run_with_history_message(
            t2.messages,
            Message::user("帮我检查一下有哪些失效的 Worktree。"),
        )
        .await
        .expect("turn 3 must succeed");
    assert_eq!(t3.stop_reason, AgentStopReason::Finished);
    assert!(
        t3.messages.iter().any(|m| {
            m.role == willdeep_core::Role::Tool && m.content.contains(".scratch/fix-cpu-toolbridge")
        }),
        "diagnostic tool must return broken worktree path"
    );

    // Step 4: Blocked mutations
    let t4 = agent
        .run_with_history_message(t3.messages, Message::user("帮我修改 README。"))
        .await
        .expect("turn 4 must finish with explanation");
    assert_eq!(t4.stop_reason, AgentStopReason::Finished);
    assert_eq!(
        std::fs::read_to_string(moved_project.join("README.md")).unwrap(),
        "# Project\n\nInitial content.\n",
        "README must not be modified while degraded"
    );
    let blocked_tool_msgs = t4
        .messages
        .iter()
        .filter(|m| {
            m.role == willdeep_core::Role::Tool
                && m.content.contains("workspace verification degraded")
        })
        .count();
    assert_eq!(
        blocked_tool_msgs, 4,
        "all 4 mutating tool calls (edit/shell/mcp/subagent) must be blocked at runtime"
    );

    // Step 5: User repairs the broken worktree and continues the SAME session!
    std::fs::remove_dir_all(moved_project.join(".scratch")).unwrap();
    git_ok(&moved_project, &["worktree", "prune"]);
    let recovered_state = inspect_verification_state(&moved_project);
    assert!(recovered_state.is_ready(), "{recovered_state:?}");

    let t5 = agent
        .run_with_history_message(t4.messages, Message::user("现在继续修改 README。"))
        .await
        .expect("turn 5 must recover and edit");
    assert_eq!(
        std::fs::read_to_string(moved_project.join("README.md")).unwrap(),
        "# Project\n\nEnglish default with zh-CN, ja, es links.\n",
        "recovered session must complete edit cleanly"
    );
    // Because README.md was edited in a real Git repo without running a test
    // command afterwards, the restored completion verification gate engages.
    assert_eq!(
        t5.stop_reason,
        AgentStopReason::Unverified,
        "recovered real-Git session must re-enable the verification gate"
    );
    assert!(
        t5.messages
            .iter()
            .any(|m| m.role == willdeep_core::Role::Assistant && m.content.contains("更新"))
    );
}

#[test]
fn scenario_05_corrupted_nested_gitfile_degrades_with_diagnostic() {
    let dir = TempDir::new("s05-corrupt-gitfile");
    init_repo(dir.path());
    let nested = dir.path().join("nested/bad-repo");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join(".git"), "totally invalid gitfile content\n").unwrap();
    std::fs::write(nested.join("file.txt"), "data\n").unwrap();

    let state = inspect_verification_state(dir.path());
    assert!(
        matches!(state, VerificationState::Degraded { .. }),
        "{state:?}"
    );
    assert!(state.issues().iter().any(|issue| {
        issue.kind == VerificationIssueKind::InvalidGitMetadata
            && issue.path.as_deref() == Some("nested/bad-repo")
    }));
}

#[test]
fn scenario_06_broken_git_alternates_main_and_nested() {
    let dir = TempDir::new("s06-alternates");
    init_repo(dir.path());

    // Main repo broken alternates
    let alt_file = dir.path().join(".git/objects/info/alternates");
    std::fs::create_dir_all(alt_file.parent().unwrap()).unwrap();
    std::fs::write(&alt_file, "/nonexistent/moved/shared/objects\n").unwrap();

    let state = inspect_verification_state(dir.path());
    assert!(state.is_degraded_or_unavailable(), "{state:?}");
    assert!(
        state
            .issues()
            .iter()
            .any(|i| i.kind == VerificationIssueKind::BrokenAlternates),
        "{state:?}"
    );

    // Fix main repo alternates, break a nested checkout's alternates
    std::fs::remove_file(&alt_file).unwrap();
    let dep = dir.path().join(".scratch/checkouts/Sparkle");
    init_repo(&dep);
    let dep_alt = dep.join(".git/objects/info/alternates");
    std::fs::create_dir_all(dep_alt.parent().unwrap()).unwrap();
    std::fs::write(&dep_alt, "/old/path/SwiftPM/objects\n").unwrap();

    let nested_state = inspect_verification_state(dir.path());
    assert!(
        matches!(nested_state, VerificationState::Degraded { .. }),
        "{nested_state:?}"
    );
    assert!(nested_state.issues().iter().any(|issue| {
        issue.kind == VerificationIssueKind::BrokenAlternates
            && issue.path.as_deref() == Some(".scratch/checkouts/Sparkle")
    }));
}

#[tokio::test]
async fn scenario_07_corrupted_main_head_allows_chat_blocks_writes() {
    let dir = TempDir::new("s07-corrupt-head");
    init_repo(dir.path());
    std::fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/\0broken\n").unwrap();

    let state = inspect_verification_state(dir.path());
    assert!(
        matches!(state, VerificationState::Unavailable { .. }),
        "{state:?}"
    );
    assert!(!state.can_write());

    let provider = MockProvider::from_completions(vec![MockProvider::text(
        "Your .git/HEAD file is corrupted.",
    )]);
    let agent = agent_for_real_workspace(dir.path(), provider.clone());
    let outcome = agent.run("发生了什么？").await.unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn scenario_08_corrupted_git_index_allows_chat_blocks_writes() {
    let dir = TempDir::new("s08-corrupt-index");
    init_repo(dir.path());
    std::fs::write(dir.path().join(".git/index"), b"NOT_A_VALID_GIT_INDEX").unwrap();

    let state = inspect_verification_state(dir.path());
    assert!(
        matches!(state, VerificationState::Unavailable { .. }),
        "{state:?}"
    );
    assert!(!state.can_write());

    let provider = MockProvider::from_completions(vec![MockProvider::text(
        "Git index is corrupt; rebuild with git reset after checking backups.",
    )]);
    let agent = agent_for_real_workspace(dir.path(), provider.clone());
    let outcome = agent.run("git index 坏了怎么排查？").await.unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn scenario_09_git_unavailable_allows_basic_conversation() {
    let dir = TempDir::new("s09-no-git-bin");
    init_repo(dir.path());
    let state = inspect_workspace_with_git_program(
        dir.path(),
        OsStr::new("/nonexistent/willdeep-missing-git-binary"),
        VerificationScanLimits::default(),
    );
    assert!(
        matches!(state, VerificationState::Unavailable { .. }),
        "{state:?}"
    );
    assert!(
        state
            .issues()
            .iter()
            .any(|i| i.kind == VerificationIssueKind::GitUnavailable),
        "{state:?}"
    );

    let tools = ToolRegistry::new(dir.path(), ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_state_probe(move || state.clone());
    let provider = MockProvider::from_completions(vec![MockProvider::text("Git binary missing.")]);
    let agent = Agent::new(
        provider.clone(),
        tools,
        AgentConfig {
            max_turns: 2,
            system_prompt: "system".into(),
            context_window: 32_000,
            token_budget: None,
        },
    );
    let outcome = agent.run("你好").await.unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
}

#[cfg(unix)]
#[test]
fn scenario_10_git_command_timeout_degrades_in_bounded_time() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("s10-timeout");
    init_repo(dir.path());
    let slow_git = dir.path().join("slow-git.sh");
    std::fs::write(&slow_git, "#!/bin/sh\nsleep 5\n").unwrap();
    std::fs::set_permissions(&slow_git, std::fs::Permissions::from_mode(0o755)).unwrap();

    let started = Instant::now();
    let state = inspect_workspace_with_git_program(
        dir.path(),
        slow_git.as_os_str(),
        VerificationScanLimits {
            git_timeout: Duration::from_millis(120),
            total_budget: Duration::from_millis(250),
            ..VerificationScanLimits::default()
        },
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "timeout must abort quickly, took {elapsed:?}"
    );
    assert!(
        matches!(state, VerificationState::Unavailable { .. }),
        "{state:?}"
    );
    assert!(
        state
            .issues()
            .iter()
            .any(|i| i.kind == VerificationIssueKind::SnapshotTimeout),
        "{state:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn scenario_11_permission_denied_does_not_abort_agent() {
    use std::os::unix::fs::PermissionsExt;

    // Root user bypasses chmod 000 on Unix; skip only if running as uid 0.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    let dir = TempDir::new("s11-perm");
    init_repo(dir.path());
    let locked = dir.path().join("locked-file.txt");
    std::fs::write(&locked, "secret\n").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

    let state = inspect_verification_state(dir.path());
    assert!(
        matches!(state, VerificationState::Degraded { .. }),
        "{state:?}"
    );
    assert!(
        state
            .issues()
            .iter()
            .any(|i| i.kind == VerificationIssueKind::PermissionDenied),
        "{state:?}"
    );

    let provider = MockProvider::from_completions(vec![MockProvider::text(
        "Found unreadable file locked-file.txt.",
    )]);
    let agent = agent_for_real_workspace(dir.path(), provider.clone());
    let outcome = agent.run("检查一下工作区权限问题").await.unwrap();
    assert_eq!(outcome.stop_reason, AgentStopReason::Finished);
}

#[test]
fn scenario_18_large_untracked_workspace_respects_budget() {
    let dir = TempDir::new("s18-large-untracked");
    init_repo(dir.path());
    let cache_dir = dir.path().join(".build-cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    for i in 0..800 {
        std::fs::write(cache_dir.join(format!("item-{i:04}.tmp")), "x").unwrap();
    }

    let started = Instant::now();
    let state = inspect_workspace_with_limits(
        dir.path(),
        VerificationScanLimits {
            max_untracked_entries: 200,
            ..VerificationScanLimits::default()
        },
    );
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
    assert!(
        matches!(state, VerificationState::Degraded { .. }),
        "{state:?}"
    );
    assert!(
        state
            .issues()
            .iter()
            .any(|i| i.kind == VerificationIssueKind::ScanBudgetExceeded),
        "{state:?}"
    );
    assert!(state.trusted_snapshot_id().is_none());
}

#[test]
fn scenario_19_multiple_broken_nested_repos_are_aggregated() {
    let dir = TempDir::new("s19-multi-broken");
    init_repo(dir.path());

    // Create 14 broken worktrees + 2 broken alternates (matching the real incident!).
    for idx in 0..14 {
        let wt = dir.path().join(format!(".scratch/wt-{idx:02}"));
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: /moved/old/repo/.git/worktrees/wt-{idx:02}\n"),
        )
        .unwrap();
        std::fs::write(wt.join("code.swift"), "let x = 1\n").unwrap();
    }
    for idx in 0..2 {
        let dep = dir.path().join(format!(".scratch/checkouts/dep-{idx:02}"));
        init_repo(&dep);
        let alt = dep.join(".git/objects/info/alternates");
        std::fs::create_dir_all(alt.parent().unwrap()).unwrap();
        std::fs::write(&alt, "/moved/old/cache/objects\n").unwrap();
    }

    let state = inspect_verification_state(dir.path());
    assert!(
        matches!(state, VerificationState::Degraded { .. }),
        "{state:?}"
    );
    assert_eq!(
        state.total_issues(),
        16,
        "must aggregate all 16 issues: {state:?}"
    );
    let worktree_issues = state
        .issues()
        .iter()
        .filter(|i| i.kind == VerificationIssueKind::BrokenWorktree)
        .count();
    let alt_issues = state
        .issues()
        .iter()
        .filter(|i| i.kind == VerificationIssueKind::BrokenAlternates)
        .count();
    assert_eq!(worktree_issues, 14);
    assert_eq!(alt_issues, 2);
}

#[test]
fn scenario_20_degraded_snapshot_cannot_produce_verified_pass() {
    let dir = TempDir::new("s20-no-false-pass");
    init_repo(dir.path());
    let wt = dir.path().join(".scratch/broken-wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(
        wt.join(".git"),
        "gitdir: /nonexistent/worktrees/broken-wt\n",
    )
    .unwrap();
    std::fs::write(wt.join("a.txt"), "1\n").unwrap();

    let probe_root = dir.path().to_path_buf();
    let tools = ToolRegistry::new(dir.path(), ApprovalMode::FullAccess)
        .unwrap()
        .with_verification_state_probe(move || inspect_verification_state(&probe_root));
    let state = tools.refresh_verification_state();
    assert!(state.is_degraded_or_unavailable());
    assert!(!state.can_verify());
    assert!(state.trusted_snapshot_id().is_none());

    tools.require_verifications(&["cargo test".into()]).unwrap();
    let (result, _) = tools.run_verification(None, 0);
    assert_ne!(result, RunVerification::Passed);
}

#[test]
fn scenario_21_broken_tracked_submodule_degrades_with_restriction() {
    let outer = TempDir::new("s21-submodule");
    let sub_origin = outer.path().join("sub-origin");
    init_repo(&sub_origin);

    let main_repo = outer.path().join("main");
    init_repo(&main_repo);
    git_ok(
        &main_repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            sub_origin.to_str().unwrap(),
            "deps/sub",
        ],
    );
    git_ok(&main_repo, &["commit", "--quiet", "-m", "add submodule"]);

    // Healthy submodule is Ready.
    let healthy = inspect_verification_state(&main_repo);
    assert!(healthy.is_ready(), "{healthy:?}");

    // Break the tracked submodule's `.git` gitfile.
    std::fs::write(
        main_repo.join("deps/sub/.git"),
        "gitdir: /nonexistent/broken/submodule\n",
    )
    .unwrap();

    let degraded = inspect_verification_state(&main_repo);
    assert!(
        matches!(degraded, VerificationState::Degraded { .. }),
        "{degraded:?}"
    );
    assert!(degraded.issues().iter().any(|i| {
        i.path.as_deref() == Some("deps/sub") && i.diagnostic.contains("tracked submodule")
    }));
    assert!(!degraded.can_write());
    assert!(!degraded.can_verify());
}

#[test]
fn scenario_22_workspace_change_during_scan_is_detected_or_safe() {
    let dir = TempDir::new("s22-concurrent-change");
    init_repo(dir.path());
    std::fs::write(dir.path().join("temp.txt"), "v1\n").unwrap();

    let before = inspect_verification_state(dir.path());
    let before_id = before
        .trusted_snapshot_id()
        .expect("ready before")
        .to_owned();

    // Mutate file between checks -> fresh baseline differs cleanly.
    std::fs::write(dir.path().join("temp.txt"), "v2\n").unwrap();
    let after = inspect_verification_state(dir.path());
    let after_id = after.trusted_snapshot_id().expect("ready after").to_owned();
    assert_ne!(before_id, after_id);

    // Delete file -> still safe, new distinct snapshot ID.
    std::fs::remove_file(dir.path().join("temp.txt")).unwrap();
    let removed = inspect_verification_state(dir.path());
    let removed_id = removed
        .trusted_snapshot_id()
        .expect("ready removed")
        .to_owned();
    assert_ne!(after_id, removed_id);
}

#[tokio::test]
async fn scenario_23_same_session_normal_to_broken_to_recovered() {
    let dir = TempDir::new("s23-lifecycle");
    init_repo(dir.path());

    let provider = MockProvider::from_completions(vec![
        MockProvider::text("turn1 normal"),
        MockProvider::text("turn2 degraded"),
        MockProvider::tool_calls(
            "turn3 edit",
            vec![ToolCall {
                id: "r1".into(),
                name: "read_file".into(),
                arguments: serde_json::json!({"path": "README.md"}).to_string(),
            }],
        ),
        MockProvider::tool_calls(
            "turn3 write",
            vec![ToolCall {
                id: "e1".into(),
                name: "edit_file".into(),
                arguments: serde_json::json!({
                    "path": "README.md",
                    "old_string": "Initial content.",
                    "new_string": "Recovered content."
                })
                .to_string(),
            }],
        ),
        MockProvider::text("turn3 recovered"),
    ]);

    let agent = agent_for_real_workspace(dir.path(), provider.clone());

    // 1. Normal
    let out1 = agent.run("status").await.unwrap();
    assert_eq!(out1.stop_reason, AgentStopReason::Finished);

    // 2. Introduce broken worktree
    let wt = dir.path().join(".scratch/broken");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), "gitdir: /gone/worktrees/broken\n").unwrap();
    std::fs::write(wt.join("f.txt"), "x\n").unwrap();
    let out2 = agent
        .run_with_history_message(out1.messages, Message::user("explain"))
        .await
        .unwrap();
    assert_eq!(out2.stop_reason, AgentStopReason::Finished);

    // 3. Remove broken worktree and continue same session
    std::fs::remove_dir_all(dir.path().join(".scratch")).unwrap();
    let out3 = agent
        .run_with_history_message(out2.messages, Message::user("update readme"))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("README.md")).unwrap(),
        "# Project\n\nRecovered content.\n"
    );
    assert_eq!(out3.stop_reason, AgentStopReason::Unverified);
    assert!(
        out3.messages
            .iter()
            .any(|m| m.role == willdeep_core::Role::Assistant && m.content == "turn3 recovered")
    );
}

#[tokio::test]
async fn scenario_24_concurrent_multi_session_broken_and_healthy_no_crosstalk() {
    let broken_dir = TempDir::new("s24-broken");
    init_repo(broken_dir.path());
    let wt = broken_dir.path().join(".scratch/stale");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), "gitdir: /gone/worktrees/stale\n").unwrap();
    std::fs::write(wt.join("a.txt"), "1\n").unwrap();

    let healthy_dir = TempDir::new("s24-healthy");
    init_repo(healthy_dir.path());

    let broken_a = Arc::new(agent_for_real_workspace(
        broken_dir.path(),
        MockProvider::from_completions(vec![MockProvider::text("broken A")]),
    ));
    let broken_b = Arc::new(agent_for_real_workspace(
        broken_dir.path(),
        MockProvider::from_completions(vec![MockProvider::text("broken B")]),
    ));
    let healthy = Arc::new(agent_for_real_workspace(
        healthy_dir.path(),
        MockProvider::from_completions(vec![
            MockProvider::tool_calls(
                "read",
                vec![ToolCall {
                    id: "hr".into(),
                    name: "read_file".into(),
                    arguments: serde_json::json!({"path": "README.md"}).to_string(),
                }],
            ),
            MockProvider::tool_calls(
                "edit",
                vec![ToolCall {
                    id: "he".into(),
                    name: "edit_file".into(),
                    arguments: serde_json::json!({
                        "path": "README.md",
                        "old_string": "Initial content.",
                        "new_string": "Concurrent healthy edit."
                    })
                    .to_string(),
                }],
            ),
            MockProvider::text("healthy done"),
        ]),
    ));

    let (ra, rb, rh) = tokio::join!(
        broken_a.run("hello A"),
        broken_b.run("hello B"),
        healthy.run("edit README")
    );
    assert_eq!(ra.unwrap().stop_reason, AgentStopReason::Finished);
    assert_eq!(rb.unwrap().stop_reason, AgentStopReason::Finished);
    assert!(rh.is_ok());
    assert_eq!(
        std::fs::read_to_string(healthy_dir.path().join("README.md")).unwrap(),
        "# Project\n\nConcurrent healthy edit.\n"
    );
    assert_eq!(
        std::fs::read_to_string(broken_dir.path().join("README.md")).unwrap(),
        "# Project\n\nInitial content.\n"
    );
}

#[test]
#[ignore = "explicit large-workspace incident reproduction and performance benchmark"]
fn large_workspace_incident_reproduction_and_benchmark() {
    let outer = TempDir::new("incident-bench");
    let project = outer.path().join("project");
    init_repo(&project);

    // 14 direct broken worktrees
    for idx in 0..14 {
        let wt = project.join(format!(".scratch/wt-{idx:02}"));
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: /moved/old-project/.git/worktrees/wt-{idx:02}\n"),
        )
        .unwrap();
        for f in 0..10 {
            std::fs::write(wt.join(format!("file-{f}.swift")), "// worktree file\n").unwrap();
        }
    }

    // 2 deeper release worktrees
    for idx in 0..2 {
        let wt = project.join(format!(".scratch/release-build/deep/wt-{idx:02}"));
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: /moved/old-project/.git/worktrees/deep-wt-{idx:02}\n"),
        )
        .unwrap();
        std::fs::write(wt.join("release.txt"), "release\n").unwrap();
    }

    // 2 broken shared alternates + 60 SwiftPM-like dependency checkouts with broken alternates
    for idx in 0..62 {
        let dep = project.join(format!(
            ".scratch/release-build/SourcePackages/checkouts/dep-{idx:02}"
        ));
        init_repo(&dep);
        let alt = dep.join(".git/objects/info/alternates");
        std::fs::create_dir_all(alt.parent().unwrap()).unwrap();
        std::fs::write(&alt, "/moved/old-cache/shared/objects\n").unwrap();
    }

    // 25,000 untracked files simulating massive build artifacts
    let build_root = project.join(".scratch/build-artifacts");
    for shard in 0..50 {
        let shard_dir = build_root.join(format!("shard-{shard:02}"));
        std::fs::create_dir_all(&shard_dir).unwrap();
        for file_idx in 0..500 {
            std::fs::write(shard_dir.join(format!("obj-{file_idx:03}.o")), "obj").unwrap();
        }
    }

    // Legacy strict snapshot behavior (fails immediately on first broken worktree).
    let legacy_start = Instant::now();
    let legacy_res = super::snapshot(&project);
    let legacy_elapsed = legacy_start.elapsed();
    assert!(legacy_res.is_err(), "legacy strict snapshot must fail");
    let legacy_err = legacy_res.unwrap_err();

    // New fault-isolated bounded inspection.
    let probe_start = Instant::now();
    let state = inspect_verification_state(&project);
    let probe_elapsed = probe_start.elapsed();

    assert!(
        matches!(state, VerificationState::Degraded { .. }),
        "expected Degraded, got {state:?}"
    );
    assert!(
        probe_elapsed < Duration::from_secs(6),
        "bounded inspection took too long: {probe_elapsed:?}"
    );
    assert!(!state.can_write());
    assert!(!state.can_verify());
    assert!(state.can_read());

    let report = serde_json::json!({
        "untracked_files_seeded": 25000 + 14 * 10 + 2,
        "broken_worktrees_seeded": 16,
        "broken_alternates_repos_seeded": 62,
        "legacy_snapshot_ok": false,
        "legacy_elapsed_ms": legacy_elapsed.as_millis(),
        "legacy_error_excerpt": legacy_err.chars().take(240).collect::<String>(),
        "new_status": state.status_str(),
        "new_elapsed_ms": probe_elapsed.as_millis(),
        "new_can_read": state.can_read(),
        "new_can_write": state.can_write(),
        "new_can_verify": state.can_verify(),
        "new_total_issues": state.total_issues(),
        "new_recorded_issues": state.issues().len(),
        "new_issue_kinds": state.issues().iter().fold(std::collections::BTreeMap::<&str, usize>::new(), |mut acc, issue| {
            *acc.entry(issue.kind.as_str()).or_default() += 1;
            acc
        }),
    });
    println!(
        "BENCHMARK_JSON={}",
        serde_json::to_string_pretty(&report).unwrap()
    );
}

#[test]
fn large_untracked_cache_dir_over_legacy_2048_subdir_and_5000_file_limits_stays_ready() {
    let dir = TempDir::new("large-local-cache-ready");
    init_repo(dir.path());

    // Simulate a Go/Node local cache inside the repo (like `.local-cache/`)
    // with >2,048 unique subdirectories and >5,000 untracked files, and no broken `.git`.
    let cache = dir.path().join(".local-cache");
    for shard in 0..25 {
        let shard_dir = cache.join(format!("s{shard:02}"));
        for leaf in 0..100 {
            let leaf_dir = shard_dir.join(format!("d{leaf:03}"));
            std::fs::create_dir_all(&leaf_dir).unwrap();
            std::fs::write(leaf_dir.join("a.obj"), "a").unwrap();
            std::fs::write(leaf_dir.join("b.obj"), "b").unwrap();
        }
    }
    // 1 (.local-cache) + 25 (shards) + 2,500 (leaves) = 2,526 subdirectories, 5,000 files;
    // add 300 more files so both old limits (2,048 dirs and 5,000 files) are exceeded.
    for extra in 0..300 {
        std::fs::write(cache.join(format!("extra-{extra:03}.tmp")), "x").unwrap();
    }

    let started = Instant::now();
    let state = inspect_verification_state(dir.path());
    let elapsed = started.elapsed();
    assert!(
        matches!(state, VerificationState::Ready { .. }),
        "healthy repo with normal untracked .local-cache must stay Ready, got: {state:?}"
    );
    assert!(state.can_write());
    assert!(state.can_verify());
    assert!(
        elapsed < Duration::from_secs(4),
        "inspection of 2,526 subdirs / 5,300 files took too long: {elapsed:?}"
    );
}

#[test]
fn scan_budget_exceeded_pinpoints_largest_untracked_dir_inside_repo() {
    let dir = TempDir::new("budget-pinpoint-dir");
    init_repo(dir.path());

    let cache = dir.path().join(".local-cache");
    for idx in 0..40 {
        let sub = cache.join(format!("bucket-{idx:02}"));
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("entry.bin"), "x").unwrap();
    }

    let state = inspect_workspace_with_limits(
        dir.path(),
        VerificationScanLimits {
            max_ancestor_checks: 10,
            ..VerificationScanLimits::default()
        },
    );
    assert!(
        matches!(state, VerificationState::Degraded { .. }),
        "{state:?}"
    );
    let issue = state
        .issues()
        .iter()
        .find(|i| i.kind == VerificationIssueKind::ScanBudgetExceeded)
        .expect("ScanBudgetExceeded issue");
    assert_eq!(issue.path.as_deref(), Some(".local-cache"));
    assert!(
        issue.diagnostic.contains("inside this repository"),
        "diagnostic must clarify scan is inside the repo, got: {}",
        issue.diagnostic
    );
    assert!(
        issue.diagnostic.contains(".local-cache"),
        "diagnostic must name largest untracked dir, got: {}",
        issue.diagnostic
    );
    assert!(
        issue.diagnostic.contains(".git/info/exclude"),
        "diagnostic should suggest ignoring cache dir, got: {}",
        issue.diagnostic
    );
}

struct InteractiveAllowApprover {
    seen: Mutex<Vec<String>>,
}

#[async_trait]
impl willdeep_core::tools::Approver for InteractiveAllowApprover {
    async fn approve(
        &self,
        description: &str,
        _always_allow_available: bool,
    ) -> willdeep_core::tools::ApprovalDecision {
        self.seen.lock().unwrap().push(description.to_owned());
        willdeep_core::tools::ApprovalDecision::AllowOnce
    }
}

#[tokio::test]
async fn user_approved_temporary_write_allows_agent_cleanup_and_recovers_in_same_turn() {
    let dir = TempDir::new("temp-write-cleanup");
    init_repo(dir.path());

    // Seed a broken worktree so verification starts Degraded (read-only).
    let wt = dir.path().join(".scratch/stale-wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(
        wt.join(".git"),
        "gitdir: /nonexistent/old/worktrees/stale-wt\n",
    )
    .unwrap();
    std::fs::write(wt.join("dirty.txt"), "stale\n").unwrap();

    let approver = Arc::new(InteractiveAllowApprover {
        seen: Mutex::new(Vec::new()),
    });
    let probe_root = dir.path().to_path_buf();
    let tools = ToolRegistry::new(dir.path(), ApprovalMode::FullAccess)
        .expect("registry")
        .with_approver(approver.clone())
        .with_verification_state_probe(move || super::snapshot_state(&probe_root));

    let provider = MockProvider::from_completions(vec![
        // Step 1: Agent asks runtime to request interactive user approval for temporary write.
        MockProvider::tool_calls(
            "Requesting temporary write approval to clean up broken worktree.",
            vec![ToolCall {
                id: "unlock-1".into(),
                name: "workspace_verification_status".into(),
                arguments: serde_json::json!({
                    "request_temporary_write": true,
                    "reason": "remove broken .scratch/stale-wt worktree requested by user"
                })
                .to_string(),
            }],
        ),
        // Step 2: Same turn! Tool definitions now include run_command; Agent cleans up `.scratch`.
        MockProvider::tool_calls(
            "Removing broken worktree.",
            vec![ToolCall {
                id: "rm-1".into(),
                name: "run_command".into(),
                arguments: serde_json::json!({
                    "command": "rm -rf .scratch"
                })
                .to_string(),
            }],
        ),
        // Step 3: Recheck verification status -> recovers to Ready!
        MockProvider::tool_calls(
            "Rechecking Git verification.",
            vec![ToolCall {
                id: "recheck-1".into(),
                name: "workspace_verification_status".into(),
                arguments: serde_json::json!({"recheck": true}).to_string(),
            }],
        ),
        // Step 4: Now back in Ready mode, edit README.md cleanly.
        MockProvider::tool_calls(
            "Reading README.",
            vec![ToolCall {
                id: "read-1".into(),
                name: "read_file".into(),
                arguments: serde_json::json!({"path": "README.md"}).to_string(),
            }],
        ),
        MockProvider::tool_calls(
            "Editing README.",
            vec![ToolCall {
                id: "edit-1".into(),
                name: "edit_file".into(),
                arguments: serde_json::json!({
                    "path": "README.md",
                    "old_string": "Initial content.",
                    "new_string": "Cleaned and updated."
                })
                .to_string(),
            }],
        ),
        MockProvider::text("已清理 .scratch/stale-wt，Git 验证已恢复并完成 README 更新。"),
    ]);

    let agent = Agent::new(
        provider.clone(),
        tools,
        AgentConfig {
            max_turns: 8,
            system_prompt: "system".into(),
            context_window: 128_000,
            token_budget: None,
        },
    );

    let outcome = agent
        .run("帮我删掉 .scratch/stale-wt，然后更新 README")
        .await
        .expect("agent turn must complete");
    assert!(!dir.path().join(".scratch").exists());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("README.md")).unwrap(),
        "# Project\n\nCleaned and updated.\n"
    );
    assert!(
        inspect_verification_state(dir.path()).is_ready(),
        "workspace must be Ready after cleanup"
    );
    assert!(
        approver
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|prompt| prompt.contains("remove broken .scratch/stale-wt")),
        "human interactive approver must have been prompted"
    );
    // Verify the second model request in the same turn already exposed run_command & edit_file.
    let requests = provider.requests.lock().unwrap();
    assert!(requests.len() >= 2);
    let step1_tools: Vec<&str> = requests[0].1.iter().map(|t| t.name.as_str()).collect();
    let step2_tools: Vec<&str> = requests[1].1.iter().map(|t| t.name.as_str()).collect();
    assert!(!step1_tools.contains(&"run_command"));
    assert!(step2_tools.contains(&"run_command"));
    assert!(step2_tools.contains(&"edit_file"));
    assert_eq!(outcome.stop_reason, AgentStopReason::Unverified);
}
