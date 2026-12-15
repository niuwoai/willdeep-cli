//! 脱离作业的结束通知。
//!
//! `run_in_background` 的命令活得比宿主进程久，没有句柄可等，完成与否只能看
//! 磁盘上的记录。TUI 与无头运行都靠这里把「作业结束」变成内核事件；投递权用
//! 作业目录里的标记领取，同一次结束只向模型讲一遍；活跃执行者优先领取。

use willdeep_core::{DetachedJobStore, EventKernel, JobState};

/// An active execution owns completion delivery. A TUI is only an observer
/// during a Runtime turn; even before its first task snapshot, the execution
/// lock prevents it from stealing a result into a different in-memory kernel.
pub(crate) fn publish_finished_jobs_for_tui(
    kernel: &EventKernel,
    jobs: &DetachedJobStore,
    sessions: &willdeep_core::SessionStore,
    kernel_store: &willdeep_core::kernel_store::KernelStore,
    session_id: uuid::Uuid,
    running: bool,
    runtime_turn: bool,
) -> anyhow::Result<usize> {
    if (running && runtime_turn)
        || !jobs.owned_by(&session_id.to_string()).iter().any(|job| {
            jobs.state(job) != JobState::Running
                && !jobs.directory().join(&job.id).join("delivered").exists()
        })
    {
        return Ok(0);
    }
    let _ownership = if running {
        // Local turns already own the execution lock and share this kernel.
        None
    } else {
        match (willdeep_core::checkpoint::SessionCheckpointSink {
            store: sessions.clone(),
            session_id,
        })
        .claim()
        {
            Ok(ownership) => Some(ownership),
            Err(willdeep_core::session::SessionError::ConcurrentUpdate(_)) => return Ok(0),
            Err(error) => return Err(error.into()),
        }
    };
    publish_finished_jobs(kernel, jobs, kernel_store, session_id)
}

/// 把会话名下已结束、尚未投递的作业发布成内核事件，返回这次新发布了几条。
///
/// 「不知道」不当成失败上报：失败是有退出码的，进程没留下退出码只说明我们
/// 不知道它怎么结束的，把它说成失败会让人去查一个并不存在的错误。
pub(crate) fn publish_finished_jobs(
    kernel: &EventKernel,
    jobs: &DetachedJobStore,
    kernel_store: &willdeep_core::kernel_store::KernelStore,
    session_id: uuid::Uuid,
) -> anyhow::Result<usize> {
    use willdeep_runtime_protocol::kernel_event::DeliveryState;
    let mut pending = Vec::new();
    for job in jobs.owned_by(&session_id.to_string()) {
        // Limit held file descriptors and leave room in the session journal.
        if pending.len() >= 32 {
            break;
        }
        if job.id.is_empty()
            || job.id.contains(['/', '\\'])
            || matches!(job.id.as_str(), "." | "..")
        {
            continue;
        }
        let state = jobs.state(&job);
        let kind = match state {
            JobState::Running => continue,
            JobState::Finished { exit_code: 0 } => "job.completed",
            JobState::Finished { .. } => "job.failed",
            JobState::Vanished => "job.vanished",
        };
        let directory = jobs.directory().join(&job.id);
        if !directory.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let marker = directory.join("delivered");
        if marker.try_exists()? {
            continue;
        }
        // A process lock is released on crash. Never stamp the durable marker
        // until the matching event is recoverable from the session journal.
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let lock = options.open(directory.join("delivery.lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => continue,
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        if marker.try_exists()? {
            continue;
        }
        if jobs.is_expected_preview_expiry(&job, state) {
            jobs.claim_delivery(&job)?;
            continue;
        }
        let Some(notice) = jobs.notice(&job) else {
            continue;
        };
        let mut event = willdeep_core::host_event(
            session_id,
            willdeep_runtime_protocol::EventSource::Task,
            kind,
            if matches!(state, JobState::Finished { exit_code: 0 }) {
                willdeep_runtime_protocol::EventPriority::Normal
            } else {
                willdeep_runtime_protocol::EventPriority::Urgent
            },
            willdeep_core::kernel::InterruptPolicy::YieldAtBoundary,
            job.label.lines().next().unwrap_or(&job.id).to_owned(),
            Some(notice),
            Some(format!("job:{}", job.id)),
            false,
        );
        // 命令输出是工具产出，不因为宿主转发就变成可信正文。正文是合同 v1
        // 的通知，渲染器已就地净化，标记之后内核不再整段转义框架。
        event.content_provenance = willdeep_runtime_protocol::ContentProvenance::Tool;
        event.metadata.insert(
            willdeep_core::kernel::NOTICE_CONTRACT_KEY.to_owned(),
            willdeep_core::kernel::NOTICE_CONTRACT_V1.to_owned(),
        );
        let id = kernel
            .publish(event, willdeep_core::DedupPolicy::Once)
            .event_id();
        pending.push((job, id, lock));
    }
    if pending.is_empty() {
        return Ok(0);
    }
    // Save even on a deduplicated retry. A previous save may have failed,
    // or the process may have stopped between the rename and the marker.
    let events = kernel.session_events(session_id);
    kernel_store.save_session(session_id, &events)?;
    let mut published = 0;
    for (job, id, _lock) in pending {
        let Some(event) = events.iter().find(|event| event.event_id == id) else {
            anyhow::bail!("Background completion was evicted before it could be saved");
        };
        if jobs.claim_delivery(&job)? && event.delivery.state == DeliveryState::Pending {
            published += 1;
        }
    }
    Ok(published)
}

/// 普通后台作业需要交回退出结果。临时预览在服务就绪后即可结束前台轮次。
pub(crate) fn has_blocking_jobs(jobs: &DetachedJobStore, session_id: uuid::Uuid) -> bool {
    jobs.owned_by(&session_id.to_string())
        .iter()
        .any(|job| !job.preview && jobs.state(job) == JobState::Running)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recorded_preview_expiry_skips_failure_delivery() {
        for (preview, status, expect_delivery) in [
            (true, Some("timed_out"), false),
            (true, Some("failed"), true),
            (true, None, true),
            (false, Some("timed_out"), true),
        ] {
            let session_id = uuid::Uuid::new_v4();
            let home = std::env::temp_dir().join(format!("job-delivery-{session_id}"));
            let jobs = DetachedJobStore::new(&home);
            let job = willdeep_core::DetachedJob {
                id: format!("job_{}", uuid::Uuid::new_v4().simple()),
                command: "preview fixture".into(),
                label: "preview fixture".into(),
                workspace: home.clone(),
                pid: std::process::id(),
                started_marker: None,
                created_at: 1,
                owner: Some(session_id.to_string()),
                preview,
            };
            let dir = jobs.directory().join(&job.id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("meta.json"), serde_json::to_vec(&job).unwrap()).unwrap();
            if let Some(status) = status {
                let result = serde_json::json!({ "status": status, "finished_at": 2 });
                std::fs::write(
                    dir.join("result.json"),
                    serde_json::to_vec(&result).unwrap(),
                )
                .unwrap();
            }
            // A command can also exit 124 on its own.
            std::fs::write(dir.join("exit"), "124").unwrap();
            let kernel = EventKernel::new();
            assert_eq!(
                publish_finished_jobs(
                    &kernel,
                    &jobs,
                    &willdeep_core::kernel_store::KernelStore::new(&home),
                    session_id
                )
                .unwrap(),
                usize::from(expect_delivery),
                "preview={preview}, status={status:?}"
            );
            assert!(dir.join("delivered").exists());
            assert_eq!(
                kernel.pending_wake_authority(session_id).is_some(),
                expect_delivery
            );
            let events = kernel.snapshot();
            if expect_delivery {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].kind, "job.failed");
                assert_eq!(
                    events[0].priority,
                    willdeep_runtime_protocol::EventPriority::Urgent
                );
            } else {
                assert!(events.is_empty());
                let output = jobs.render_output(&job, None);
                assert!(output.contains("status: timed_out"));
            }
            assert_eq!(
                publish_finished_jobs(
                    &kernel,
                    &jobs,
                    &willdeep_core::kernel_store::KernelStore::new(&home),
                    session_id
                )
                .unwrap(),
                0
            );
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn failed_persistence_can_be_retried_after_restart_without_rerunning_the_job() {
        let session = uuid::Uuid::new_v4();
        let home = std::env::temp_dir().join(format!("job-notice-{session}"));
        let jobs = DetachedJobStore::new(&home);
        let store = willdeep_core::kernel_store::KernelStore::new(&home);
        let job = willdeep_core::DetachedJob {
            id: format!("job_{}", uuid::Uuid::new_v4().simple()),
            command: "fixture".into(),
            label: "done".into(),
            workspace: home.clone(),
            pid: std::process::id(),
            started_marker: None,
            created_at: 1,
            owner: Some(session.to_string()),
            preview: false,
        };
        let dir = jobs.directory().join(&job.id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("meta.json"), serde_json::to_vec(&job).unwrap()).unwrap();
        std::fs::write(dir.join("exit"), "0").unwrap();
        let blocked = home.join("agent-events");
        std::fs::write(&blocked, "occupied").unwrap();
        assert!(publish_finished_jobs(&EventKernel::new(), &jobs, &store, session).is_err());
        assert!(!dir.join("delivered").exists());
        std::fs::remove_file(blocked).unwrap();
        let fresh = EventKernel::new();
        assert_eq!(
            publish_finished_jobs(&fresh, &jobs, &store, session).unwrap(),
            1
        );
        assert_eq!(store.load_session(session).unwrap().len(), 1);
        // Simulate a second interruption after journal persistence but before
        // acknowledgement. Restoring the pending event must not duplicate it.
        std::fs::remove_file(dir.join("delivered")).unwrap();
        let restored = EventKernel::new();
        willdeep_core::kernel_store::restore_into(&restored, &store);
        assert_eq!(
            publish_finished_jobs(&restored, &jobs, &store, session).unwrap(),
            1
        );
        assert_eq!(
            publish_finished_jobs(&restored, &jobs, &store, session).unwrap(),
            0
        );
        assert_eq!(store.load_session(session).unwrap().len(), 1);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn active_executor_keeps_completion_and_idle_tui_delivers_once() {
        let home =
            std::env::temp_dir().join(format!("job-delivery-owner-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let sessions = willdeep_core::SessionStore::new(&home);
        let mut session = willdeep_core::Session::new(home.clone(), None, "owner regression");
        sessions.save(&mut session).unwrap();
        let jobs = DetachedJobStore::new(&home).with_owner(session.id.to_string());
        let job = willdeep_core::DetachedJob {
            id: format!("job_{}", uuid::Uuid::new_v4().simple()),
            command: "printf result".into(),
            label: "finished job".into(),
            workspace: home.clone(),
            pid: std::process::id(),
            started_marker: None,
            created_at: 1,
            owner: Some(session.id.to_string()),
            preview: false,
        };
        let dir = jobs.directory().join(&job.id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("meta.json"), serde_json::to_vec(&job).unwrap()).unwrap();
        std::fs::write(dir.join("exit"), "0").unwrap();
        std::fs::write(dir.join("stdout.log"), "result").unwrap();
        let kernel = EventKernel::new();
        let kernel_store = willdeep_core::kernel_store::KernelStore::new(&home);
        let deliver = |running, runtime_turn| {
            publish_finished_jobs_for_tui(
                &kernel,
                &jobs,
                &sessions,
                &kernel_store,
                session.id,
                running,
                runtime_turn,
            )
            .unwrap()
        };
        assert_eq!(deliver(true, true), 0);
        assert!(!dir.join("delivered").exists());
        let owner = willdeep_core::checkpoint::SessionCheckpointSink {
            store: sessions.clone(),
            session_id: session.id,
        }
        .claim()
        .unwrap();
        assert_eq!(
            deliver(false, false),
            0,
            "a not-yet-refreshed TUI must respect another executor"
        );
        assert!(!dir.join("delivered").exists());
        drop(owner);
        assert_eq!(deliver(false, false), 1);
        assert!(dir.join("delivered").exists());
        assert_eq!(deliver(false, false), 0);
        assert_eq!(kernel_store.load_session(session.id).unwrap().len(), 1);
        let local_job = willdeep_core::DetachedJob {
            id: format!("job_{}", uuid::Uuid::new_v4().simple()),
            ..job
        };
        let local_dir = jobs.directory().join(&local_job.id);
        std::fs::create_dir_all(&local_dir).unwrap();
        std::fs::write(
            local_dir.join("meta.json"),
            serde_json::to_vec(&local_job).unwrap(),
        )
        .unwrap();
        std::fs::write(local_dir.join("exit"), "0").unwrap();
        std::fs::write(local_dir.join("stdout.log"), "local result").unwrap();
        let _local_owner = willdeep_core::checkpoint::SessionCheckpointSink {
            store: sessions.clone(),
            session_id: session.id,
        }
        .claim()
        .unwrap();
        assert_eq!(deliver(true, false), 1, "local turns share the TUI kernel");
        assert_eq!(kernel_store.load_session(session.id).unwrap().len(), 2);
        std::fs::remove_dir_all(home).unwrap();
    }
}
