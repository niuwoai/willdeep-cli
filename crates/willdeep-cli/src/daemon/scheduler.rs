//! 定时任务的触发端（`willdeep-scheduler` 内置插件的宿主能力）。
//!
//! 插件的 MCP 进程只活一轮，没法自己计时；计时归常驻的 daemon。每
//! [`TICK`] 看一次 `$WILLDEEP_HOME/schedules.json`，到期的任务各开一个**全新**
//! Runtime 会话、把任务的 prompt 当第一句发出去（与 Xedit 的 Automations 一致）。
//!
//! Runtime 原生任务独立于入口插件。旧任务一次性迁移，原插件未启用的任务
//! 保持暂停；每次运行持久化配置快照与状态，由管理 API 维护配置和历史。

use std::{collections::BTreeSet, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use tokio::{task::JoinSet, time::Instant};
use willdeep_core::provider::safe_error_detail;

use super::{ServerState, automation_control};

/// 内置定时任务插件的 id，见 `builtin_plugins::PACKAGES`。
pub(super) const SCHEDULER_PLUGIN_ID: &str = "willdeep-scheduler";

/// 调度粒度。任务最短间隔是 1 分钟，30 秒的检查足够准时。
pub(super) const TICK: Duration = Duration::from_secs(30);

// Scans have a much coarser cadence than session schedules. Read their shared
// ledger at most once a minute, even if a previous pass missed several ticks.
const AUTOMATION_POLL: Duration = Duration::from_secs(60);

/// daemon 启动后常驻：每 [`TICK`] 触发一次到期任务。IO 都是同步的小文件读写，
/// 放到阻塞线程池里做，不占事件循环。
pub(super) fn spawn(state: Arc<ServerState>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut scans = JoinSet::new();
        let mut next_poll = Instant::now();
        let mut shutdown = state.shutdown.subscribe();
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = interval.tick() => {}
            }
            // A slow ledger lock or admission cannot stall ordinary schedules or
            // enqueue another copy of the same pass.
            if let Some(Err(_)) = scans.try_join_next() {
                let _ = state
                    .events
                    .append("automation.error", "Scheduler interrupted");
            }
            if scans.is_empty()
                && Instant::now() >= next_poll
                && state.work_gate.try_read().is_ok_and(|gate| !*gate)
            {
                next_poll = Instant::now() + AUTOMATION_POLL;
                scans.spawn(poll_automations(state.clone()));
            }
            let state = state.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let now = now();
                let offset = willdeep_core::schedule::local_utc_offset(now);
                if let Err(error) = fire_due(&state, now, offset) {
                    let _ = state
                        .events
                        .append("schedule.error", format!("error={error:#}"));
                }
            })
            .await;
        }
    });
}

fn due_scans(schedules: Vec<(PathBuf, u64, u32, u64)>, now: u64) -> BTreeSet<(PathBuf, u64, u64)> {
    schedules
        .into_iter()
        .filter_map(|(root, revision, minutes, last)| {
            let interval = u64::from(minutes) * 60;
            (interval != 0 && (last == 0 || now.saturating_sub(last) >= interval))
                .then_some((root, revision, last))
        })
        .collect()
}

async fn poll_automations(state: Arc<ServerState>) {
    let home = state.home.clone();
    let due = tokio::task::spawn_blocking(move || {
        crate::automations::schedules(&home).map(|schedules| due_scans(schedules, now()))
    })
    .await
    .context("Automation scheduler interrupted")
    .flatten();
    let report = |error: anyhow::Error| {
        let _ = state
            .events
            .append("automation.error", safe_error_detail(&error.to_string()));
    };
    let due = match due {
        Ok(due) => due,
        Err(error) => return report(error),
    };
    match crate::automations::waiting(&state.home) {
        Ok(roots) => {
            for root in roots {
                if let Err(e) = automation_control::scheduled_delivery(&state, root).await {
                    report(e);
                }
            }
        }
        Err(e) => report(e),
    }
    for (root, revision, last) in due {
        if let Err(error) = automation_control::scheduled_scan(&state, root, revision, last).await {
            report(error);
        }
    }
}

pub(super) fn fire_due(state: &ServerState, now: u64, utc_offset: i64) -> Result<usize> {
    super::schedule_engine::tick(state, now, utc_offset)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_ticks_use_seconds_skip_future_and_deduplicate_missed_intervals() {
        let schedules = vec![
            ("new".into(), 1, 60, 0),
            ("due".into(), 2, 15, 100),
            ("due".into(), 2, 15, 100),
            ("early".into(), 3, 15, 101),
            ("future".into(), 4, 15, u64::MAX),
            ("invalid".into(), 5, 0, 0),
            ("late".into(), 6, 1, 1),
        ];
        assert_eq!(
            due_scans(schedules, 1000),
            BTreeSet::from([
                ("new".into(), 1, 0),
                ("due".into(), 2, 100),
                ("late".into(), 6, 1),
            ])
        );
    }
}
