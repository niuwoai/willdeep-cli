use willdeep_runtime_client::RuntimeClient;
use willdeep_runtime_protocol::{RuntimeTask, TaskStatus};

use super::{DaemonProgress, HandoffMode};
use crate::i18n::Language;

pub(super) fn blocked_hint(language: Language, mode: HandoffMode) -> &'static str {
    match mode {
        HandoffMode::Upgrade { .. } => language.text(
            "Runtime 升级已停止：还有待处理的审批或提问。请在终端运行 `willdeep daemon pending`，按任务 ID 找到对应项，处理后重试升级。",
            "Runtime upgrade stopped: an approval or question is pending. Run `willdeep daemon pending` in a terminal, match the task ID, resolve the item, then retry the upgrade.",
            "承認または質問への回答が必要なため、Runtime の更新を停止しました。端末で `willdeep daemon pending` を実行し、タスク ID が一致する項目を処理してから再試行してください。",
        ),
        HandoffMode::Restart => language.text(
            "Runtime 重启已停止：还有待处理的审批或提问。请在终端运行 `willdeep daemon pending`，按任务 ID 找到对应项，处理后重试重启。",
            "Runtime restart stopped: an approval or question is pending. Run `willdeep daemon pending` in a terminal, match the task ID, resolve the item, then retry the restart.",
            "承認または質問への回答が必要なため、Runtime の再起動を停止しました。端末で `willdeep daemon pending` を実行し、タスク ID が一致する項目を処理してから再試行してください。",
        ),
    }
}

/// Older daemons may not expose the task list. The caller still handles the
/// authoritative drain response and can give the pending command as a fallback.
pub(super) async fn report_waiting_tasks(
    client: &RuntimeClient,
    language: Language,
    report: DaemonProgress<'_>,
) -> bool {
    match client.tasks().await {
        Ok(response) => match response.into_result() {
            Ok(tasks) => report_task_lines(&tasks, language, report),
            Err(_) => false,
        },
        Err(_) => false,
    }
}

fn report_task_lines(
    tasks: &[RuntimeTask],
    language: Language,
    report: DaemonProgress<'_>,
) -> bool {
    let mut found = false;
    for task in tasks {
        let kind = match task.status {
            TaskStatus::WaitingApproval => {
                language.text("等待审批", "Waiting for approval", "承認待ち")
            }
            TaskStatus::WaitingAnswer => {
                language.text("等待回答", "Waiting for an answer", "回答待ち")
            }
            _ => continue,
        };
        found = true;
        let id = task.id;
        let session = task.session_id.map(|id| id.to_string());
        report(match session {
            Some(session) => format!("{kind} · task={id} · session={session}"),
            None => format!("{kind} · task={id}"),
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn task(id: u128, session: Option<u128>, status: TaskStatus) -> RuntimeTask {
        RuntimeTask {
            id: uuid::Uuid::from_u128(id),
            session_id: session.map(uuid::Uuid::from_u128),
            turn_id: None,
            agent_id: None,
            event_start_sequence: 0,
            status,
            workspace: Some("/fixture-private-workspace".into()),
            profile: None,
            prompt_excerpt: Some("private fixture prompt".into()),
            origin_client: None,
            created_at: 0,
            started_at: None,
            completed_at: None,
            exit_code: None,
            failure_domain: None,
        }
    }

    #[test]
    fn reports_only_blocking_tasks_and_never_the_prompt_or_workspace() {
        let approval = task(1, Some(2), TaskStatus::WaitingApproval);
        let question = task(3, None, TaskStatus::WaitingAnswer);
        let running = task(4, Some(5), TaskStatus::Running);
        let lines = Mutex::new(Vec::<String>::new());
        let report = |line| lines.lock().unwrap().push(line);
        assert!(!report_task_lines(
            std::slice::from_ref(&running),
            Language::En,
            &report
        ));
        assert!(report_task_lines(
            &[approval.clone(), question.clone(), running],
            Language::En,
            &report
        ));
        assert_eq!(
            lines.into_inner().unwrap(),
            [
                format!(
                    "Waiting for approval · task={} · session={}",
                    approval.id,
                    approval.session_id.unwrap()
                ),
                format!("Waiting for an answer · task={}", question.id),
            ]
        );
    }

    #[tokio::test]
    async fn upgrade_reports_gates_already_waiting_or_arriving_during_drain() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::{sync::Arc, time::Duration};

        use axum::{Json, Router, extract::State, http::StatusCode, routing, serve};
        use willdeep_runtime_protocol::{ApiRequest, ApiResponse};

        for (initially_waiting, drain_accepted) in [(true, false), (false, false), (false, true)] {
            let waiting = Arc::new(AtomicBool::new(initially_waiting));
            let app = Router::new()
                .route("/v1/health", routing::get(|| async {
                    Json(serde_json::json!({"status": "running", "version": "0.0.0", "pid": 0, "uptime_seconds": 0}))
                }))
                .route("/v1/api", routing::post(|State(waiting): State<Arc<AtomicBool>>, Json(request): Json<ApiRequest>| async move {
                    assert_eq!(request.operation, "task.list");
                    let tasks = if waiting.load(Ordering::Relaxed) {
                        vec![task(1, Some(2), TaskStatus::WaitingApproval)]
                    } else {
                        vec![]
                    };
                    Json(ApiResponse::ok(tasks, "0.0.0", Some(request.request_id)))
                }))
                .route("/v1/internal/drain", routing::post(move |State(waiting): State<Arc<AtomicBool>>| async move {
                    assert!(!waiting.swap(true, Ordering::Relaxed), "preflight must block before requesting drain");
                    if drain_accepted { StatusCode::ACCEPTED } else { StatusCode::CONFLICT }
                }))
                .with_state(waiting);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { serve(listener, app).await.unwrap() });
            let home = std::env::temp_dir()
                .join(format!("willdeep-upgrade-gate-{}", uuid::Uuid::new_v4()));
            let paths = super::super::DaemonPaths::new(&home);
            std::fs::create_dir_all(&paths.directory).unwrap();
            super::super::write_state(
                &paths.state,
                &super::super::DaemonState {
                    schema: super::super::STATE_SCHEMA,
                    version: "0.0.0".into(),
                    pid: 0,
                    address,
                    token: uuid::Uuid::new_v4().to_string(),
                    started_at: 0,
                    local_transport: None,
                },
            )
            .unwrap();
            let lines = Mutex::new(Vec::<String>::new());
            let report = |line| lines.lock().unwrap().push(line);
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                super::super::upgrade(
                    &home,
                    1,
                    super::super::HandoffMode::Upgrade { force: false },
                    Language::En,
                    &report,
                ),
            )
            .await;
            server.abort();
            assert!(server.await.unwrap_err().is_cancelled());
            std::fs::remove_dir_all(&home).unwrap();
            assert_eq!(
                result.unwrap().unwrap_err().to_string(),
                blocked_hint(Language::En, HandoffMode::Upgrade { force: false })
            );
            let lines = lines.into_inner().unwrap();
            assert_eq!(lines.len(), if drain_accepted { 2 } else { 1 });
            assert_eq!(
                lines.last().unwrap(),
                &format!(
                    "Waiting for approval · task={} · session={}",
                    uuid::Uuid::from_u128(1),
                    uuid::Uuid::from_u128(2)
                )
            );
        }
    }

    #[test]
    fn every_locale_gives_a_terminal_command_for_viewing_pending_items() {
        for language in [Language::ZhCn, Language::En, Language::Ja] {
            for mode in [HandoffMode::Upgrade { force: false }, HandoffMode::Restart] {
                assert!(blocked_hint(language, mode).contains("`willdeep daemon pending`"));
            }
        }
    }
}
