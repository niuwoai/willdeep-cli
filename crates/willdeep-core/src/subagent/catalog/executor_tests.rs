//! Test the real scheduler, process protocol, file import and verifier together.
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
test ! -e private.txt
case "$brief" in *"grep -qx"*) exit 11;; esac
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
        fs::remove_dir_all(root).unwrap();
    }
}
