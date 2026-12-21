//! Test the real scheduler, process protocol, prepared workspace and verifier together.
//! Use a child test process so no parallel test sees a different PATH.
use super::*;
use crate::subagent::{DelegationIntent, ExternalKind, TaskPacket, with_external_intent};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use willdeep_runtime_protocol::agent_team::WorkerVerification;

const CLI: &str = r#"#!/bin/sh
set -eu
brief=$(cat)
test -f input.txt && test "$(cat input.txt)" = context || exit 10
test "$(cat private.txt)" = 'do not copy' || exit 14
case "$brief" in *"grep -qx"*|*"do not copy"*) exit 11;; esac
# AGY receives a stream-json event, so the file reference's quotes are escaped.
case "$brief" in
    *"请用agy 看一下仓库里最近的3次git提次"*|*"查看 input.txt"*|*'@external:agy 检查 @file:\"input.txt\"'*)
        test "${0##*/}" = agy || exit 17
        test ! -e already-ran || exit 15
        touch already-ran
        printf '%s\n' '{"event":"result","result":{"status":"SUCCESS","response":"fixture git report"}}'
        exit 0 ;;
    *"@external:agy fail fixture"*) exit 16 ;;
esac
if test -f result.txt; then
    test "$(cat result.txt)" = partial
    case "$brief" in *verifier-failure*) :;; *) exit 12;; esac
    echo done > result.txt
else
    echo partial > result.txt
fi
case "$0" in
    */codex)
        echo '{"type":"turn.started"}'
        echo '{"type":"item.completed","item":{"type":"agent_message","text":"all done"}}'
        echo '{"type":"turn.completed","usage":{"input_tokens":3,"output_tokens":2}}' ;;
    */agy)
        echo '{"status":"SUCCESS","response":"all done"}' ;;
    */claude)
        echo '{"type":"result","subtype":"success","is_error":false,"result":"all done","usage":{"input_tokens":4,"output_tokens":2}}' ;;
    *) exit 13 ;;
esac
"#;

#[derive(Default)]
struct HostEvents(Mutex<Vec<AgentEvent>>);

#[async_trait::async_trait]
impl EventSink for HostEvents {
    async fn emit(&self, event: AgentEvent) {
        self.0.lock().unwrap().push(event);
    }
}

struct SummaryProvider {
    requests: AtomicUsize,
    retry: bool,
}

#[async_trait::async_trait]
impl Provider for SummaryProvider {
    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
    ) -> Result<Completion, ProviderError> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        assert!(tools.is_empty());
        assert!(
            messages
                .iter()
                .any(|message| message.content.contains("fixture git report"))
        );
        let tool_calls = if self.retry {
            vec![crate::ToolCall {
                id: "unexpected".into(),
                name: "spawn_agent".into(),
                arguments: r#"{"executor":"agy","prompt":"查看 input.txt"}"#.into(),
            }]
        } else {
            Vec::new()
        };
        Ok(Completion {
            content: "summary of fixture git report".into(),
            reasoning: None,
            tool_calls,
            finish_reason: Some("stop".into()),
            usage: None,
        })
    }
}

async fn check_host_dispatch(
    prompt: &str,
    mode: crate::subagent::DelegationMode,
    retry: bool,
    fails: bool,
) {
    let (mut catalog, _, internal, root) = fixture(false, 1);
    let workspace = root.join("workspace");
    fs::write(workspace.join("input.txt"), "context").unwrap();
    fs::write(workspace.join("private.txt"), "do not copy").unwrap();
    let events = Arc::new(HostEvents::default());
    let parent = Arc::new(SummaryProvider {
        requests: AtomicUsize::new(0),
        retry,
    });
    catalog.external_agents.agy = mode;
    let agent = crate::Agent::new(
        parent.clone(),
        crate::ToolRegistry::new(&workspace, crate::ApprovalMode::ReadOnly).unwrap(),
        crate::AgentConfig {
            max_turns: 2,
            system_prompt: "fixture".into(),
            context_window: 32000,
            token_budget: None,
        },
    )
    .with_subagents(Arc::new(catalog.with_event_sink(events.clone())))
    .with_event_sink(events.clone());
    let outcome = agent.run(prompt).await;
    if retry {
        assert!(matches!(outcome, Err(AgentError::SubagentBlocked(_))));
    } else if fails {
        assert!(outcome.is_err());
    } else {
        assert_eq!(outcome.unwrap().final_text, "summary of fixture git report");
    }
    assert_eq!(parent.requests.load(Ordering::Relaxed), usize::from(!fails));
    assert!(internal.histories.lock().unwrap().is_empty());
    assert_eq!(workspace.join("already-ran").exists(), !fails);
    let events = events.0.lock().unwrap();
    let requests: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolRequested(call) => Some(call),
            _ => None,
        })
        .collect();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].name, "spawn_agent");
    assert_eq!(requests[0].parsed_arguments().unwrap()["executor"], "agy");
    assert!(events.iter().any(|event| matches!(event,
        AgentEvent::ToolCompleted { call, is_error, output } if call.id == requests[0].id && *is_error == fails && (fails || output.contains("fixture git report"))
    )));
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn external_catalog_repairs_only_after_a_real_host_check() {
    const MARKER: &str = "WILLDEEP_EXECUTOR_FIXTURE";
    if std::env::var_os(MARKER).is_none() {
        let bin = std::env::temp_dir().join(format!("worker-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&bin).unwrap();
        for name in ["claude", "codex", "agy"] {
            let path = bin.join(name);
            fs::write(&path, CLI).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "external_catalog_repairs_only_after_a_real_host_check",
                "--nocapture",
            ])
            .env("PATH", path)
            .env(MARKER, &bin)
            .env_remove("CODEX_HOME")
            .output()
            .unwrap();
        fs::remove_dir_all(&bin).unwrap();
        assert!(
            run.status.success() && String::from_utf8_lossy(&run.stdout).contains("1 passed"),
            "{run:?}"
        );
        return;
    }

    for (prompt, mode, retry, fails) in [
        (
            "请用agy 看一下仓库里最近的3次git提次",
            crate::subagent::DelegationMode::Ask,
            false,
            false,
        ),
        (
            r#"@external:agy 检查 @file:"input.txt""#,
            crate::subagent::DelegationMode::Ask,
            false,
            false,
        ),
        (
            "查看 input.txt",
            crate::subagent::DelegationMode::Auto,
            true,
            false,
        ),
        (
            "@external:agy fail fixture",
            crate::subagent::DelegationMode::Ask,
            false,
            true,
        ),
        (
            "请用agy 看一下仓库里最近的3次git提次",
            crate::subagent::DelegationMode::Off,
            false,
            true,
        ),
    ] {
        check_host_dispatch(prompt, mode, retry, fails).await;
    }

    for kind in [ExternalKind::Claude, ExternalKind::Codex, ExternalKind::Agy] {
        let (catalog, background, provider, root) = fixture(false, 1);
        let catalog = catalog.with_parent_approval_mode(crate::SharedApprovalMode::new(
            crate::ApprovalMode::FullAccess,
        ));
        let mut pinned = catalog.profile(Some("generalist")).unwrap();
        pinned.external_executor = Some(catalog.external_agents.binding(kind));
        let mut manual = catalog.clone();
        assert!(
            manual
                .bind_executor(&mut pinned, &args("generalist"), true, false)
                .is_err()
        );
        manual.manual_executor = Some(kind);
        let forbidden = SpawnAgentArgs {
            prompt: "禁止派给 Claude、Codex 和 agy".into(),
            ..args("generalist")
        };
        assert!(
            manual
                .bind_executor(&mut pinned, &forbidden, true, false)
                .is_err()
        );
        manual
            .bind_executor(&mut pinned, &args("generalist"), true, false)
            .unwrap();
        let workspace = root.join("workspace").canonicalize().unwrap();
        fs::write(workspace.join("input.txt"), "context").unwrap();
        fs::write(workspace.join("private.txt"), "do not copy").unwrap();
        let targets = BTreeSet::from([workspace.join("result.txt")]);
        let task = TaskPacket {
            goal: "write result.txt".into(),
            read_files: vec!["input.txt".into()],
            write_files: vec!["result.txt".into()],
            verifier: Some(TaskVerifier {
                command: "grep -qx done result.txt".into(),
                expected_exit_code: None,
            }),
            max_attempts: Some(2),
            ..Default::default()
        };
        let dispatch = SpawnAgentArgs {
            executor: Some(kind),
            task: Some(task),
            ..args("generalist")
        };
        let enqueue = |id| {
            catalog.enqueue_owned(
                id,
                uuid::Uuid::new_v4(),
                dispatch.clone(),
                Some(targets.clone()),
                None,
            )
        };
        let denied = with_external_intent(
            Some(DelegationIntent::parse("禁止派给 Claude、Codex 和 agy")),
            enqueue(uuid::Uuid::new_v4()),
        )
        .await;
        assert!(matches!(denied, Err(AgentError::SubagentBlocked(_))));
        assert!(!workspace.join("result.txt").exists());

        let id = uuid::Uuid::new_v4();
        let intent = DelegationIntent::parse(&format!("允许 {}", kind.name()));
        with_external_intent(Some(intent), enqueue(id))
            .await
            .unwrap();
        let run = settled(&background, id).await;
        assert_eq!(
            run.status,
            willdeep_runtime_protocol::AgentStatus::Completed,
            "{run:?}"
        );
        let worker = run.worker.unwrap();
        assert_eq!(worker.executor.as_deref(), Some(kind.name()));
        let WorkerVerification::Passed(check) = worker.verification else {
            panic!("missing host evidence");
        };
        assert_eq!(check.attempts, 2);
        assert_eq!(
            fs::read_to_string(workspace.join("result.txt")).unwrap(),
            "done\n"
        );
        assert!(provider.histories.lock().unwrap().is_empty());
        assert_eq!(
            fs::read_to_string(workspace.join("private.txt")).unwrap(),
            "do not copy"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
