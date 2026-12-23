use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};

use crate::agent::AgentInstructionInbox;
use crate::subagent::runs::{AgentRunStore, RunRequest};
use crate::subagent::scheduler::{AgentTeamSettings, Scheduler};
use willdeep_runtime_protocol::{AgentRunReason, AgentStatus, agent_team::WorkerCheck};

const MAX_OUTPUT_BYTES: usize = 64 * 1024;

type TaskFuture = Pin<Box<dyn Future<Output = TaskResult> + Send>>;
type TaskLauncher = Arc<dyn Fn() -> TaskFuture + Send + Sync>;
type TaskLifecycleFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
type TaskLifecycleHook = Arc<dyn Fn(BackgroundTaskSnapshot) -> TaskLifecycleFuture + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundTaskKind {
    Shell,
    Subagent,
    /// `monitor` 工具盯着的命令。它的事件与结束通知由监视器自己发给事件内核
    /// （合同见 [`crate::monitor_notice`]），注册表只负责列出、停止与无头等待。
    Monitor,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundTaskStatus {
    Queued,
    Partial,
    Running,
    Blocked,
    Completed,
    Failed,
    Killed,
    TimedOut,
    LaunchFailed,
}

impl BackgroundTaskStatus {
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct BackgroundTaskSnapshot {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<uuid::Uuid>,
    /// 发起该进程内后台任务的会话。广播完成事件时只应向此会话投递内核通知。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session_id: Option<uuid::Uuid>,
    pub kind: BackgroundTaskKind,
    pub label: String,
    pub status: BackgroundTaskStatus,
    pub elapsed_millis: u64,
    /// 结束多久了；运行中为 None。侧栏靠它把已收尾的任务回收掉。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled_millis: Option<u64>,
    pub exit_code: Option<i32>,
    pub output_bytes: usize,
}

#[derive(Clone, Debug)]
pub struct BackgroundTaskEvent {
    pub snapshot: BackgroundTaskSnapshot,
    pub notice: String,
}

struct TaskRecord {
    run_request: Option<RunRequest>,
    worker_check: Option<WorkerCheck>,
    snapshot: BackgroundTaskSnapshot,
    started: Instant,
    finished: Option<Instant>,
    output: String,
    cancel: watch::Sender<bool>,
    retry: Option<TaskLauncher>,
    lifecycle: Option<TaskLifecycleHook>,
    instruction_inbox: Option<Arc<AgentInstructionInbox>>,
}

impl TaskRecord {
    fn is_workflow_task(&self) -> bool {
        self.run_request.as_ref().is_some_and(|request| {
            request
                .dispatch
                .get("workflow_owner")
                .is_some_and(|owner| !owner.is_null())
        })
    }
}

struct RegistryState {
    tasks: Vec<TaskRecord>,
    pending: VecDeque<BackgroundTaskEvent>,
    /// 报告已经由 `await_agents` 直接交给了父 Agent 的任务。它们的完成通知
    /// 不再经事件内核投第二遍。
    delivered: std::collections::HashSet<String>,
}

struct LaunchSpec {
    run_request: Option<RunRequest>,
    agent_id: Option<uuid::Uuid>,
    kind: BackgroundTaskKind,
    label: String,
    future: TaskFuture,
    retry: Option<TaskLauncher>,
    lifecycle: Option<TaskLifecycleHook>,
    instruction_inbox: Option<Arc<AgentInstructionInbox>>,
    /// 任务自己盯着取消信号并自行收尾（发结束事件、落盘），注册表不能在取消
    /// 时直接丢掉它的 future。
    cancel_aware: Option<(String, watch::Sender<bool>, watch::Receiver<bool>)>,
}

pub(crate) struct AgentRunSpec {
    pub request: Option<RunRequest>,
    pub agent_id: uuid::Uuid,
    pub kind: BackgroundTaskKind,
    pub label: String,
    pub instruction_inbox: Arc<AgentInstructionInbox>,
}

#[derive(Clone)]
pub struct BackgroundTaskRegistry {
    team_owner: Arc<Mutex<Option<std::fs::File>>>,
    run_store: Option<AgentRunStore>,
    scheduler: Scheduler,
    inner: Arc<Mutex<RegistryState>>,
    events: broadcast::Sender<BackgroundTaskEvent>,
    lifecycle: Option<TaskLifecycleHook>,
    /// 监视器往事件内核发过几条事件、还没被前端看过。前端据此决定要不要唤醒
    /// 空闲会话；这样 TUI 与无头运行不必各自再接一条通道。
    monitor_signals: Arc<AtomicUsize>,
    /// 当前 harness 绑定的执行会话；任务完成时写入 snapshot 供多 TUI 过滤。
    broadcast_owner: Arc<Mutex<Option<uuid::Uuid>>>,
}

impl Default for BackgroundTaskRegistry {
    fn default() -> Self {
        let (events, _) = broadcast::channel(64);
        Self {
            team_owner: Arc::new(Mutex::new(None)),
            run_store: None,
            scheduler: Scheduler::new(AgentTeamSettings::default()),
            inner: Arc::new(Mutex::new(RegistryState {
                tasks: Vec::new(),
                pending: VecDeque::new(),
                delivered: std::collections::HashSet::new(),
            })),
            events,
            lifecycle: None,
            monitor_signals: Arc::new(AtomicUsize::new(0)),
            broadcast_owner: Arc::new(Mutex::new(None)),
        }
    }
}

impl BackgroundTaskRegistry {
    pub fn with_broadcast_owner(self, session_id: uuid::Uuid) -> Self {
        *self.broadcast_owner.lock().expect("broadcast owner") = Some(session_id);
        self
    }
    pub(crate) fn claim_agent_team(&self) -> Result<(), String> {
        let mut owner = self
            .team_owner
            .lock()
            .map_err(|_| "Agent team ownership unavailable")?;
        if owner.is_none()
            && let Some(store) = &self.run_store
        {
            *owner = Some(store.claim()?);
        }
        Ok(())
    }
    pub fn with_agent_run_store(mut self, store: AgentRunStore) -> Self {
        self.run_store = Some(store);
        self
    }

    pub fn agent_run_store(&self) -> Option<&AgentRunStore> {
        self.run_store.as_ref()
    }
    pub fn has_pending_tasks(&self) -> bool {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .any(|task| task.snapshot.status.is_pending())
    }
    pub fn with_agent_team_settings(mut self, settings: AgentTeamSettings) -> Result<Self, String> {
        settings.validate()?;
        let settings = match &self.run_store {
            Some(store) => store.configure_team(settings)?,
            None => settings,
        };
        self.scheduler = Scheduler::new(settings);
        Ok(self)
    }

    /// Share one admission scheduler with every Harness of the same delegation
    /// family. The first frozen settings win; later sessions cannot enlarge the
    /// family's concurrency or queue by starting their own Harness.
    pub fn with_family_team(
        mut self,
        family: uuid::Uuid,
        settings: AgentTeamSettings,
    ) -> Result<Self, String> {
        settings.validate()?;
        let settings = match &self.run_store {
            Some(store) => store.configure_team(settings)?,
            None => settings,
        };
        self.scheduler = Scheduler::family(family, settings);
        Ok(self)
    }
    pub fn with_lifecycle_observer<H, HFut>(mut self, lifecycle: H) -> Self
    where
        H: Fn(BackgroundTaskSnapshot) -> HFut + Send + Sync + 'static,
        HFut: Future<Output = ()> + Send + 'static,
    {
        self.lifecycle = Some(Arc::new(move |snapshot| Box::pin(lifecycle(snapshot))));
        self
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BackgroundTaskEvent> {
        self.events.subscribe()
    }

    pub fn snapshots(&self) -> Vec<BackgroundTaskSnapshot> {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .rev()
            .take(50)
            .map(|task| {
                let mut value = task.snapshot.clone();
                if value.status == BackgroundTaskStatus::Running {
                    value.elapsed_millis = task.started.elapsed().as_millis() as u64;
                }
                value.settled_millis = task
                    .finished
                    .map(|finished| finished.elapsed().as_millis() as u64);
                value
            })
            .collect()
    }

    pub fn queued_subagents(&self) -> usize {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .filter(|task| {
                task.snapshot.kind == BackgroundTaskKind::Subagent
                    && task.snapshot.status == BackgroundTaskStatus::Queued
            })
            .count()
    }

    /// 还在跑的委派 Worker 数。不受 [`Self::snapshots`] 50 条上限影响：
    /// 目标的完成门禁不能因为列表截断而漏看一个还没回报告的 Worker。
    /// Shell 与 monitor 不算——常驻的开发服务器不该把目标永远卡在「未完成」。
    pub fn running_subagents(&self) -> usize {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .filter(|task| {
                task.snapshot.kind == BackgroundTaskKind::Subagent
                    && task.snapshot.status.is_pending()
            })
            .count()
    }

    /// 取走待投递的完成事件。报告已被 `await_agents` 交付过的任务不再返回：
    /// 同一份报告讲两遍只会浪费父 Agent 的上下文。
    pub fn drain_pending(&self) -> Vec<BackgroundTaskEvent> {
        let mut state = self.inner.lock().expect("background registry");
        let RegistryState {
            pending, delivered, ..
        } = &mut *state;
        pending
            .drain(..)
            .filter(|event| !delivered.contains(&event.snapshot.id))
            .collect()
    }

    /// 标记这个任务的报告已经直接交给了父 Agent。
    pub fn mark_delivered(&self, id: &str) {
        self.inner
            .lock()
            .expect("background registry")
            .delivered
            .insert(id.to_owned());
    }

    pub(crate) fn received_runs(&self) -> std::collections::BTreeSet<uuid::Uuid> {
        let state = self.inner.lock().expect("background registry");
        state
            .tasks
            .iter()
            .filter(|task| state.delivered.contains(&task.snapshot.id))
            .filter_map(|task| task.snapshot.run_id)
            .collect()
    }

    pub(crate) fn acknowledge_committed(
        &self,
        runs: &std::collections::BTreeSet<uuid::Uuid>,
    ) -> Result<(), String> {
        if let Some(store) = &self.run_store {
            for id in runs {
                store.acknowledge_report(*id)?;
            }
        }
        Ok(())
    }

    pub fn is_delivered(&self, id: &str) -> bool {
        self.inner
            .lock()
            .expect("background registry")
            .delivered
            .contains(id)
    }

    /// Workflow leaves are collected by their graph driver, never a parent-worker notice.
    pub fn is_workflow_task(&self, id: &str) -> bool {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .find(|task| task.snapshot.id == id)
            .is_some_and(TaskRecord::is_workflow_task)
    }

    /// Cancel every workflow-owned task, including entries outside the UI snapshot window.
    pub fn cancel_workflow_tasks(&self) {
        let agents: Vec<_> = self
            .inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .filter(|task| {
                task.snapshot.status.is_pending()
                    && task.run_request.as_ref().is_some_and(|request| {
                        request
                            .dispatch
                            .get("workflow_owner")
                            .is_some_and(|owner| !owner.is_null())
                    })
            })
            .filter_map(|task| task.snapshot.agent_id)
            .collect();
        for agent in agents {
            self.kill_agent(agent);
        }
    }

    /// 子 Agent 最近一次运行对应的后台任务句柄与快照。
    pub fn task_for_agent(&self, agent_id: uuid::Uuid) -> Option<BackgroundTaskSnapshot> {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .rev()
            .find(|task| task.snapshot.agent_id == Some(agent_id))
            .map(|task| task.snapshot.clone())
    }

    /// 任务保留下来的完整输出（子 Agent 报告保头保尾，最多 64 KiB）。
    pub fn full_output(&self, id: &str) -> Option<String> {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .find(|task| task.snapshot.id == id)
            .map(|task| task.output.clone())
    }

    pub(crate) fn append_terminal_note(&self, id: &str, note: &str) -> Result<(), String> {
        let (run_id, event) = {
            let mut state = self
                .inner
                .lock()
                .map_err(|_| "background registry unavailable")?;
            let task = state
                .tasks
                .iter_mut()
                .find(|task| task.snapshot.id == id)
                .ok_or("background task not found")?;
            if task.snapshot.status.is_pending() {
                return Err("background task is not terminal".into());
            }
            task.output = truncate(format!("{}\n\n{note}", task.output), false);
            task.snapshot.output_bytes = task.output.len();
            (
                task.snapshot.run_id,
                BackgroundTaskEvent {
                    notice: completion_notice(&task.snapshot, &task.output),
                    snapshot: task.snapshot.clone(),
                },
            )
        };
        if let (Some(store), Some(run_id)) = (&self.run_store, run_id) {
            store.append_terminal_note(run_id, note)?;
        }
        let mut state = self
            .inner
            .lock()
            .map_err(|_| "background registry unavailable")?;
        if let Some(pending) = state.pending.iter_mut().find(|e| e.snapshot.id == id) {
            *pending = event;
        }
        Ok(())
    }

    pub fn output(&self, id: &str, tail_lines: usize) -> Option<String> {
        let state = self.inner.lock().expect("background registry");
        let output = &state
            .tasks
            .iter()
            .find(|task| task.snapshot.id == id)?
            .output;
        let lines = output.lines().collect::<Vec<_>>();
        Some(lines[lines.len().saturating_sub(tail_lines.max(1))..].join("\n"))
    }

    /// The registry belongs to one harness/team; inspect all records, not the
    /// fifty most recent entries returned by the presentation snapshot.
    pub(crate) fn contains(&self, id: &str) -> bool {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .any(|task| task.snapshot.id == id)
    }

    pub(crate) fn is_pending(&self, id: &str) -> bool {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .find(|task| task.snapshot.id == id)
            .is_some_and(|task| task.snapshot.status.is_pending())
    }

    pub fn kill(&self, id: &str) -> bool {
        let state = self.inner.lock().expect("background registry");
        state
            .tasks
            .iter()
            .find(|task| task.snapshot.id == id && task.snapshot.status.is_pending())
            .is_some_and(|task| task.cancel.send(true).is_ok())
    }

    pub fn kill_agent(&self, agent_id: uuid::Uuid) -> bool {
        let state = self.inner.lock().expect("background registry");
        state
            .tasks
            .iter()
            .rev()
            .find(|task| {
                task.snapshot.agent_id == Some(agent_id) && task.snapshot.status.is_pending()
            })
            .is_some_and(|task| task.cancel.send(true).is_ok())
    }

    pub fn retry(&self, id: &str) -> Option<String> {
        self.retry_with_model(id, None)
    }

    fn retry_with_model(&self, id: &str, model: Option<&str>) -> Option<String> {
        let (agent_id, kind, label, launcher, lifecycle, instruction_inbox, mut run_request) = {
            let state = self.inner.lock().expect("background registry");
            let task = state.tasks.iter().find(|task| task.snapshot.id == id)?;
            if task.snapshot.status.is_pending() {
                return None;
            }
            (
                task.snapshot.agent_id,
                task.snapshot.kind.clone(),
                task.snapshot.label.clone(),
                task.retry.clone()?,
                task.lifecycle.clone(),
                task.instruction_inbox.clone(),
                task.run_request.clone(),
            )
        };
        let future = launcher();
        if let Some(request) = &mut run_request {
            request.request_id = uuid::Uuid::new_v4();
            request.reason = AgentRunReason::Retry;
            if let Some(model) = model {
                request.model = Some(model.to_owned());
                if let Some(dispatch) = request.dispatch.as_object_mut() {
                    dispatch.insert("model".into(), serde_json::Value::String(model.to_owned()));
                    // Only an explicit retry model selection replaces the frozen model.
                    if let Some(binding) = dispatch
                        .get_mut("execution")
                        .and_then(|execution| execution.get_mut("binding"))
                        .and_then(serde_json::Value::as_object_mut)
                    {
                        binding.insert("model".into(), serde_json::Value::String(model.to_owned()));
                    }
                }
            }
        }
        self.launch(LaunchSpec {
            run_request,
            agent_id,
            kind,
            label,
            future,
            retry: Some(launcher),
            lifecycle,
            instruction_inbox,
            cancel_aware: None,
        })
        .ok()
    }

    pub fn retry_agent(&self, agent_id: uuid::Uuid) -> Option<String> {
        self.retry_agent_with_model(agent_id, None)
    }

    pub(crate) fn retry_agent_with_model(
        &self,
        agent_id: uuid::Uuid,
        model: Option<&str>,
    ) -> Option<String> {
        let id = self
            .inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .rev()
            .find(|task| task.snapshot.agent_id == Some(agent_id))?
            .snapshot
            .id
            .clone();
        self.retry_with_model(&id, model)
    }

    pub(crate) fn run_model(&self, agent_id: uuid::Uuid) -> Option<String> {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .rev()
            .find(|task| task.snapshot.agent_id == Some(agent_id))
            .and_then(|task| task.run_request.as_ref())
            .and_then(|request| request.model.clone())
    }

    /// 取走「监视器发过事件」的计数并清零。
    pub fn take_monitor_signals(&self) -> usize {
        self.monitor_signals.swap(0, Ordering::SeqCst)
    }

    pub(crate) fn signal_monitor_event(&self) {
        self.monitor_signals.fetch_add(1, Ordering::SeqCst);
    }

    /// 这个子 Agent 最近一次运行的状态。
    pub fn agent_status(&self, agent_id: uuid::Uuid) -> Option<BackgroundTaskStatus> {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .rev()
            .find(|task| task.snapshot.agent_id == Some(agent_id))
            .map(|task| task.snapshot.status.clone())
    }

    /// 后台任务句柄（`agent_xxxxxx`）对应的子 Agent id。
    pub fn agent_for_task(&self, id: &str) -> Option<uuid::Uuid> {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .find(|task| task.snapshot.id == id)
            .and_then(|task| task.snapshot.agent_id)
    }

    pub fn instruct_agent(&self, agent_id: uuid::Uuid, instruction: String) -> bool {
        self.inner
            .lock()
            .expect("background registry")
            .tasks
            .iter()
            .rev()
            .find(|task| {
                task.snapshot.agent_id == Some(agent_id)
                    && task.snapshot.status == BackgroundTaskStatus::Running
            })
            .and_then(|task| task.instruction_inbox.as_ref())
            .is_some_and(|inbox| inbox.push(instruction))
    }

    /// Internal lifecycle entry. Callers must complete their own approval
    /// before registering work; no command-launch API is publicly exported.
    pub(crate) fn start_retriable<F, Fut>(
        &self,
        kind: BackgroundTaskKind,
        label: String,
        launcher: F,
    ) -> String
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = TaskResult> + Send + 'static,
    {
        let launcher: TaskLauncher = Arc::new(move || Box::pin(launcher()));
        let future = launcher();
        self.launch(LaunchSpec {
            run_request: None,
            agent_id: None,
            kind,
            label,
            future,
            retry: Some(launcher),
            lifecycle: None,
            instruction_inbox: None,
            cancel_aware: None,
        })
        .expect("shell admission is unrestricted")
    }

    /// Adopt work that already owns a live process (for example a foreground
    /// command moved to the background at its deadline). Not retriable: the
    /// process state cannot be reconstructed by calling a launcher again.
    pub(crate) fn start_once(
        &self,
        kind: BackgroundTaskKind,
        label: String,
        future: impl Future<Output = TaskResult> + Send + 'static,
    ) -> String {
        self.launch(LaunchSpec {
            run_request: None,
            agent_id: None,
            kind,
            label,
            future: Box::pin(future),
            retry: None,
            lifecycle: None,
            instruction_inbox: None,
            cancel_aware: None,
        })
        .expect("shell admission is unrestricted")
    }

    /// 起一个监视器。`run` 拿到分配好的 `mon_xxxxxx` 句柄和取消信号，**自己**
    /// 负责在取消、超时、刷屏时停进程并发结束事件；不可重试。
    pub(crate) fn start_monitor<F, Fut>(&self, label: String, run: F) -> String
    where
        F: FnOnce(String, watch::Receiver<bool>) -> Fut,
        Fut: Future<Output = TaskResult> + Send + 'static,
    {
        let id = new_task_id(&BackgroundTaskKind::Monitor);
        let (cancel, cancelled) = watch::channel(false);
        let future = Box::pin(run(id.clone(), cancelled.clone()));
        self.launch(LaunchSpec {
            run_request: None,
            agent_id: None,
            kind: BackgroundTaskKind::Monitor,
            label,
            future,
            retry: None,
            lifecycle: None,
            instruction_inbox: None,
            cancel_aware: Some((id, cancel, cancelled)),
        })
        .expect("monitor admission is unrestricted")
    }

    #[cfg(test)]
    pub(crate) fn start_retriable_with_lifecycle<F, Fut, H, HFut>(
        &self,
        agent_id: uuid::Uuid,
        kind: BackgroundTaskKind,
        label: String,
        instruction_inbox: Arc<AgentInstructionInbox>,
        launcher: F,
        lifecycle: H,
    ) -> Result<String, String>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = TaskResult> + Send + 'static,
        H: Fn(BackgroundTaskSnapshot) -> HFut + Send + Sync + 'static,
        HFut: Future<Output = ()> + Send + 'static,
    {
        self.start_agent_run(
            AgentRunSpec {
                request: None,
                agent_id,
                kind,
                label,
                instruction_inbox,
            },
            launcher,
            lifecycle,
        )
    }

    pub(crate) fn start_agent_run<F, Fut, H, HFut>(
        &self,
        spec: AgentRunSpec,
        launcher: F,
        lifecycle: H,
    ) -> Result<String, String>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = TaskResult> + Send + 'static,
        H: Fn(BackgroundTaskSnapshot) -> HFut + Send + Sync + 'static,
        HFut: Future<Output = ()> + Send + 'static,
    {
        let AgentRunSpec {
            request: run_request,
            agent_id,
            kind,
            label,
            instruction_inbox,
        } = spec;
        let launcher: TaskLauncher = Arc::new(move || Box::pin(launcher()));
        let lifecycle: TaskLifecycleHook = Arc::new(move |snapshot| Box::pin(lifecycle(snapshot)));
        let future = launcher();
        self.launch(LaunchSpec {
            run_request,
            agent_id: Some(agent_id),
            kind,
            label,
            future,
            retry: Some(launcher),
            lifecycle: Some(lifecycle),
            instruction_inbox: Some(instruction_inbox),
            cancel_aware: None,
        })
    }

    pub(crate) fn available_agent_capacity(&self) -> Result<usize, String> {
        self.scheduler.remaining_capacity()
    }

    fn launch(&self, spec: LaunchSpec) -> Result<String, String> {
        if spec.kind == BackgroundTaskKind::Subagent {
            self.claim_agent_team()?;
        }
        let LaunchSpec {
            run_request,
            agent_id,
            kind,
            label,
            future,
            retry,
            lifecycle,
            instruction_inbox,
            cancel_aware,
        } = spec;
        let agent_id = if kind == BackgroundTaskKind::Subagent {
            Some(agent_id.unwrap_or_else(uuid::Uuid::new_v4))
        } else {
            agent_id
        };
        let run_request = run_request.or_else(|| {
            agent_id.map(|agent_id| RunRequest {
                request_id: uuid::Uuid::new_v4(),
                agent_id,
                reason: AgentRunReason::Spawn,
                label: label.clone(),
                model: None,
                max_turns: None,
                token_budget: None,
                timeout_seconds: None,
                dispatch: serde_json::Value::Null,
            })
        });
        let mut state = self.inner.lock().expect("background registry");
        if let Some(request) = &run_request
            && let Some(task) = state
                .tasks
                .iter()
                .find(|task| task.snapshot.run_id == Some(request.request_id))
        {
            if task.run_request.as_ref().is_none_or(|previous| {
                previous.agent_id != request.agent_id || previous.dispatch != request.dispatch
            }) {
                return Err("Agent request ID was reused with a different task".into());
            }
            return Ok(task.snapshot.id.clone());
        }
        let ticket = if kind == BackgroundTaskKind::Subagent {
            Some(
                self.scheduler
                    .reserve(agent_id.ok_or("subagent identity is missing")?)?,
            )
        } else {
            None
        };
        let queued = ticket.as_ref().is_some_and(|ticket| ticket.queued);
        let self_cancelling = cancel_aware.is_some();
        let (id, cancel, mut cancelled) = match cancel_aware {
            Some(parts) => parts,
            None => {
                let (cancel, cancelled) = watch::channel(false);
                (
                    run_request
                        .as_ref()
                        .map(|request| format!("agent_{}", request.request_id.simple()))
                        .unwrap_or_else(|| new_task_id(&kind)),
                    cancel,
                    cancelled,
                )
            }
        };
        let owner_session_id = *self.broadcast_owner.lock().expect("broadcast owner");
        let snapshot = BackgroundTaskSnapshot {
            id: id.clone(),
            run_id: run_request.as_ref().map(|request| request.request_id),
            agent_id,
            owner_session_id,
            kind,
            label,
            status: if queued {
                BackgroundTaskStatus::Queued
            } else {
                BackgroundTaskStatus::Running
            },
            elapsed_millis: 0,
            settled_millis: None,
            exit_code: None,
            output_bytes: 0,
        };
        if let (Some(store), Some(request)) = (&self.run_store, &run_request) {
            let (record, created) = store.create(request.clone())?;
            if !created && record.status != AgentStatus::Queued {
                return Ok(id);
            }
        }
        state.tasks.push(TaskRecord {
            run_request,
            worker_check: None,
            snapshot: snapshot.clone(),
            started: Instant::now(),
            finished: None,
            output: String::new(),
            cancel,
            retry,
            lifecycle: lifecycle.clone(),
            instruction_inbox,
        });
        drop(state);
        let registry = self.clone();
        let task_id = id.clone();
        let observer = self.lifecycle.clone();
        tokio::spawn(async move {
            if let Some(observer) = &observer {
                observer(snapshot.clone()).await;
            }
            if queued && let Some(lifecycle) = &lifecycle {
                lifecycle(snapshot.clone()).await;
            }
            let permit = if let Some(ticket) = ticket {
                let admission = tokio::select! {
                    biased;
                    _ = cancelled.changed() => Err("task cancelled".to_owned()),
                    result = ticket.wait() => result,
                };
                match admission {
                    Ok(permit) => Some(permit),
                    Err(error) => {
                        if let Some(event) = registry.finish(
                            &task_id,
                            TaskResult {
                                status: BackgroundTaskStatus::Killed,
                                exit_code: None,
                                output: error,
                            },
                        ) {
                            if let Some(observer) = &observer {
                                observer(event.snapshot.clone()).await;
                            }
                            if let Some(lifecycle) = &lifecycle {
                                lifecycle(event.snapshot).await;
                            }
                        }
                        return;
                    }
                }
            } else {
                None
            };
            if let (Some(store), Some(run_id)) = (&registry.run_store, snapshot.run_id)
                && let Err(error) = store.start(run_id)
            {
                if let Some(event) = registry.finish(
                    &task_id,
                    TaskResult {
                        status: BackgroundTaskStatus::Failed,
                        exit_code: None,
                        output: format!("Agent run could not start durably: {error}"),
                    },
                ) {
                    if let Some(observer) = &observer {
                        observer(event.snapshot.clone()).await;
                    }
                    if let Some(lifecycle) = &lifecycle {
                        lifecycle(event.snapshot).await;
                    }
                }
                return;
            }
            let (running, deadline) = {
                let mut state = registry.inner.lock().expect("background registry");
                let task = state
                    .tasks
                    .iter_mut()
                    .find(|task| task.snapshot.id == task_id)
                    .expect("registered task");
                task.snapshot.status = BackgroundTaskStatus::Running;
                task.started = Instant::now();
                let deadline = task
                    .run_request
                    .as_ref()
                    .and_then(|request| request.timeout_seconds)
                    .map(|seconds| {
                        tokio::time::Instant::from_std(task.started)
                            + std::time::Duration::from_secs(seconds)
                    });
                (task.snapshot.clone(), deadline)
            };
            if queued && let Some(observer) = &observer {
                observer(running.clone()).await;
            }
            if let Some(lifecycle) = &lifecycle {
                lifecycle(running).await;
            }
            let result = if self_cancelling {
                future.await
            } else {
                tokio::select! {
                    biased;
                    _ = async { if let Some(deadline) = deadline { tokio::time::sleep_until(deadline).await; } else { std::future::pending::<()>().await; } } => TaskResult {
                        status: BackgroundTaskStatus::TimedOut, exit_code: None,
                        output: "Agent run reached its execution timeout; existing workspace changes were preserved and tools were not replayed.".into(),
                    },
                    _ = cancelled.changed() => TaskResult { status: BackgroundTaskStatus::Killed, exit_code: None, output: "task cancelled".to_owned() },
                    result = future => result,
                }
            };
            drop(permit);
            if let Some(event) = registry.finish(&task_id, result) {
                if let Some(observer) = &observer {
                    observer(event.snapshot.clone()).await;
                }
                if let Some(lifecycle) = &lifecycle {
                    lifecycle(event.snapshot).await;
                }
            }
        });
        Ok(id)
    }

    /// A check is scoped to this attempt's run ID. Retries start with an empty
    /// slot, and a cancellation before settlement cannot become a verified pass.
    pub(crate) fn stage_worker_check(&self, run_id: uuid::Uuid, check: WorkerCheck) {
        let mut state = self.inner.lock().expect("background registry");
        if let Some(task) = state.tasks.iter_mut().find(|task| {
            task.snapshot.run_id == Some(run_id)
                && task.snapshot.status == BackgroundTaskStatus::Running
        }) {
            task.worker_check = Some(check);
        }
    }

    fn finish(&self, id: &str, mut result: TaskResult) -> Option<BackgroundTaskEvent> {
        let settlement = {
            let mut state = self.inner.lock().expect("background registry");
            let task = state.tasks.iter_mut().find(|task| task.snapshot.id == id)?;
            task.run_request.as_ref().map(|request| {
                (
                    request.request_id,
                    request.settle_worker(&mut result, task.worker_check.take()),
                )
            })
        };
        if let (Some(store), Some((run_id, verification))) = (&self.run_store, settlement)
            && let Err(error) = store.finish_with_verification(
                run_id,
                run_status(&result.status),
                &result.output,
                verification,
            )
        {
            eprintln!("cannot persist Agent run completion: {error}");
        }
        let event = {
            let mut state = self.inner.lock().expect("background registry");
            let task = state.tasks.iter_mut().find(|task| task.snapshot.id == id)?;
            // Shell 输出留尾（结论在末尾），子 Agent 报告留头（结论写在开头）。
            task.output = truncate(
                result.output,
                task.snapshot.kind == BackgroundTaskKind::Shell,
            );
            task.snapshot.status = result.status;
            task.snapshot.exit_code = result.exit_code;
            task.snapshot.elapsed_millis = task.started.elapsed().as_millis() as u64;
            task.snapshot.settled_millis = Some(0);
            task.snapshot.output_bytes = task.output.len();
            task.finished = Some(Instant::now());
            let snapshot = task.snapshot.clone();
            // 监视器的结束通知已经由它自己按 monitor-ended.v1 发进内核，这里
            // 再排一条 background-task-notification 就是同一件事讲两遍。
            if snapshot.kind == BackgroundTaskKind::Monitor {
                return Some(BackgroundTaskEvent {
                    notice: task.output.clone(),
                    snapshot,
                });
            }
            let event = BackgroundTaskEvent {
                notice: completion_notice(&snapshot, &task.output),
                snapshot,
            };
            if task.is_workflow_task() {
                return Some(event);
            }
            // The parent loop must not see a terminal task without its report
            // already available to drain, or an otherwise idle parent can exit.
            state.pending.push_back(event.clone());
            event
        };
        let _ = self.events.send(event.clone());
        Some(event)
    }
}

fn run_status(status: &BackgroundTaskStatus) -> AgentStatus {
    match status {
        BackgroundTaskStatus::Queued => AgentStatus::Queued,
        BackgroundTaskStatus::Running => AgentStatus::Running,
        BackgroundTaskStatus::Partial => AgentStatus::Partial,
        BackgroundTaskStatus::Completed => AgentStatus::Completed,
        BackgroundTaskStatus::Blocked => AgentStatus::Blocked,
        BackgroundTaskStatus::Killed => AgentStatus::Cancelled,
        BackgroundTaskStatus::Failed
        | BackgroundTaskStatus::TimedOut
        | BackgroundTaskStatus::LaunchFailed => AgentStatus::Failed,
    }
}

pub(crate) struct TaskResult {
    pub status: BackgroundTaskStatus,
    pub exit_code: Option<i32>,
    pub output: String,
}

/// 按后台任务合同 v1 渲染（见 [`crate::background_notice`]）。进程内任务不落盘，
/// 所以没有日志路径。
fn completion_notice(task: &BackgroundTaskSnapshot, output: &str) -> String {
    use crate::background_notice::{Notice, NoticeKind, NoticeStatus};
    let status = match task.status {
        BackgroundTaskStatus::Completed => NoticeStatus::Completed,
        BackgroundTaskStatus::Killed => NoticeStatus::Killed,
        BackgroundTaskStatus::TimedOut => NoticeStatus::TimedOut,
        BackgroundTaskStatus::LaunchFailed => NoticeStatus::LaunchFailed,
        BackgroundTaskStatus::Partial => NoticeStatus::Partial,
        BackgroundTaskStatus::Blocked => NoticeStatus::Blocked,
        BackgroundTaskStatus::Failed
        | BackgroundTaskStatus::Running
        | BackgroundTaskStatus::Queued => NoticeStatus::Failed,
    };
    crate::background_notice::render(&Notice {
        id: &task.id,
        kind: match task.kind {
            BackgroundTaskKind::Shell | BackgroundTaskKind::Monitor => NoticeKind::Shell,
            BackgroundTaskKind::Subagent => NoticeKind::Subagent,
        },
        label: &task.label,
        status,
        exit_code: task.exit_code,
        duration_seconds: Some(task.elapsed_millis / 1_000),
        output_path: None,
        stderr_path: None,
        omitted_bytes: 0,
        output,
    })
}

fn new_task_id(kind: &BackgroundTaskKind) -> String {
    let prefix = match kind {
        BackgroundTaskKind::Shell => "job",
        BackgroundTaskKind::Subagent => "agent",
        BackgroundTaskKind::Monitor => "mon",
    };
    format!(
        "{prefix}_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    )
}

fn truncate(value: String, keep_tail: bool) -> String {
    if value.len() <= MAX_OUTPUT_BYTES {
        return value;
    }
    if keep_tail {
        let mut boundary = value.len() - MAX_OUTPUT_BYTES;
        while !value.is_char_boundary(boundary) {
            boundary += 1;
        }
        return format!("[output truncated]\n{}", &value[boundary..]);
    }
    // Worker 报告：开头是任务交代，结尾是结论与运行时的 `<worker-facts>`，
    // 两头都要，只丢中间。
    keep_head_and_tail(&value, MAX_OUTPUT_BYTES * 3 / 4, MAX_OUTPUT_BYTES / 4)
}

/// 保留开头 `head` 字节与结尾 `tail` 字节（都落在字符边界上），中间标明省略了
/// 多少。给 Worker 报告用：结论与运行时尾注在最后，一刀切掉尾巴等于丢了结论。
pub(crate) fn keep_head_and_tail(value: &str, head: usize, tail: usize) -> String {
    if value.len() <= head + tail {
        return value.to_owned();
    }
    let mut head_end = head;
    while head_end > 0 && !value.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = value.len() - tail;
    while tail_start < value.len() && !value.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!(
        "{}\n[… {} bytes omitted …]\n{}",
        &value[..head_end],
        tail_start - head_end,
        &value[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn twelve_workers_admit_eight_and_cancel_queued_without_execution() {
        let registry = BackgroundTaskRegistry::default();
        let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        let mut handles = Vec::new();
        for index in 0..12 {
            let started = started.clone();
            let release = release.clone();
            handles.push(
                registry
                    .start_retriable_with_lifecycle(
                        uuid::Uuid::new_v4(),
                        BackgroundTaskKind::Subagent,
                        index.to_string(),
                        Arc::new(AgentInstructionInbox::default()),
                        move || {
                            let started = started.clone();
                            let release = release.clone();
                            async move {
                                started.send(index).unwrap();
                                release.acquire().await.unwrap().forget();
                                TaskResult {
                                    status: BackgroundTaskStatus::Completed,
                                    exit_code: None,
                                    output: index.to_string(),
                                }
                            }
                        },
                        |_| async {},
                    )
                    .unwrap(),
            );
        }
        for _ in 0..8 {
            tokio::time::timeout(std::time::Duration::from_secs(3), starts.recv())
                .await
                .unwrap()
                .unwrap();
        }
        assert!(starts.try_recv().is_err());
        assert_eq!(registry.queued_subagents(), 4);
        assert_eq!(registry.running_subagents(), 12);
        let mut events = registry.subscribe();
        assert!(registry.kill(&handles[8]));
        let cancelled = tokio::time::timeout(std::time::Duration::from_secs(3), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cancelled.snapshot.status, BackgroundTaskStatus::Killed);
        assert_eq!(registry.queued_subagents(), 3);
        release.add_permits(1);
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(3), starts.recv())
                .await
                .unwrap(),
            Some(9)
        );
        assert!(starts.try_recv().is_err());
        for handle in handles {
            registry.kill(&handle);
        }
    }

    #[tokio::test]
    async fn run_timeout_starts_after_admission_and_covers_the_entire_launcher() {
        let registry = BackgroundTaskRegistry::default()
            .with_agent_team_settings(AgentTeamSettings {
                max_concurrent: 1,
                max_queued: 1,
                token_budget: None,
            })
            .unwrap();
        let blocker = registry
            .start_retriable_with_lifecycle(
                uuid::Uuid::new_v4(),
                BackgroundTaskKind::Subagent,
                "hold".into(),
                Arc::new(AgentInstructionInbox::default()),
                || async { std::future::pending::<TaskResult>().await },
                |_| async {},
            )
            .unwrap();
        let agent_id = uuid::Uuid::new_v4();
        let run = RunRequest {
            request_id: uuid::Uuid::new_v4(),
            agent_id,
            reason: AgentRunReason::Spawn,
            label: "timeout".into(),
            model: None,
            max_turns: Some(1),
            token_budget: None,
            timeout_seconds: Some(1),
            dispatch: serde_json::Value::Null,
        };
        let _queued = registry
            .start_agent_run(
                AgentRunSpec {
                    request: Some(run),
                    agent_id,
                    kind: BackgroundTaskKind::Subagent,
                    label: "timeout".into(),
                    instruction_inbox: Arc::new(AgentInstructionInbox::default()),
                },
                || async { std::future::pending::<TaskResult>().await },
                |_| async {},
            )
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        assert_eq!(
            registry.task_for_agent(agent_id).unwrap().status,
            BackgroundTaskStatus::Queued
        );
        registry.kill(&blocker);
        tokio::time::timeout(std::time::Duration::from_secs(4), async {
            while registry
                .task_for_agent(agent_id)
                .unwrap()
                .status
                .is_pending()
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            registry.task_for_agent(agent_id).unwrap().status,
            BackgroundTaskStatus::TimedOut
        );
    }

    #[tokio::test]
    async fn retry_uses_same_queue_and_cannot_start_a_duplicate_agent() {
        let registry = BackgroundTaskRegistry::default()
            .with_agent_team_settings(AgentTeamSettings {
                max_concurrent: 1,
                max_queued: 8,
                token_budget: None,
            })
            .unwrap();
        let mut events = registry.subscribe();
        let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let agent = uuid::Uuid::new_v4();
        let first = registry
            .start_retriable_with_lifecycle(
                agent,
                BackgroundTaskKind::Subagent,
                "first".into(),
                Arc::new(AgentInstructionInbox::default()),
                move || {
                    let started = started.clone();
                    async move {
                        started.send(()).unwrap();
                        TaskResult {
                            status: BackgroundTaskStatus::Completed,
                            exit_code: None,
                            output: "done".into(),
                        }
                    }
                },
                |_| async {},
            )
            .unwrap();
        starts.recv().await.unwrap();
        events.recv().await.unwrap();
        // Completion publication precedes final lifecycle callbacks and permit release.
        while !registry.scheduler.state_is_idle_for_test() {
            tokio::task::yield_now().await;
        }
        let blocking = registry
            .start_retriable_with_lifecycle(
                uuid::Uuid::new_v4(),
                BackgroundTaskKind::Subagent,
                "hold".into(),
                Arc::new(AgentInstructionInbox::default()),
                || async { std::future::pending::<TaskResult>().await },
                |_| async {},
            )
            .unwrap();
        let retried = registry.retry(&first).unwrap();
        assert_eq!(
            registry.task_for_agent(agent).unwrap().status,
            BackgroundTaskStatus::Queued
        );
        assert!(registry.retry(&first).is_none());
        assert!(starts.try_recv().is_err());
        registry.kill(&blocking);
        tokio::time::timeout(std::time::Duration::from_secs(3), starts.recv())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(first, retried);
    }

    #[tokio::test]
    async fn completed_task_publishes_notice_and_output() {
        let registry = BackgroundTaskRegistry::default();
        let mut events = registry.subscribe();
        let id =
            registry.start_retriable(BackgroundTaskKind::Subagent, "scout".to_owned(), || async {
                TaskResult {
                    status: BackgroundTaskStatus::Completed,
                    exit_code: Some(0),
                    output: "found src/main.rs".to_owned(),
                }
            });

        let event = events.recv().await.expect("event");
        assert_eq!(event.snapshot.id, id);
        assert!(event.notice.contains("<subagent-report>"));
        assert_eq!(
            registry.output(&id, 20).as_deref(),
            Some("found src/main.rs")
        );
        assert_eq!(registry.drain_pending().len(), 1);
    }

    #[tokio::test]
    async fn cancellation_moves_task_to_killed() {
        let registry = BackgroundTaskRegistry::default();
        let mut events = registry.subscribe();
        let id = registry.start_retriable(
            BackgroundTaskKind::Shell,
            "long command".to_owned(),
            || async { std::future::pending::<TaskResult>().await },
        );
        assert!(registry.kill(&id));
        let event = events.recv().await.expect("event");
        assert_eq!(event.snapshot.status, BackgroundTaskStatus::Killed);
    }

    #[tokio::test]
    async fn retry_replays_launcher_as_a_new_task() {
        let registry = BackgroundTaskRegistry::default();
        let mut events = registry.subscribe();
        let attempts = Arc::new(AtomicUsize::new(0));
        let launch_attempts = attempts.clone();
        let id = registry.start_retriable(
            BackgroundTaskKind::Shell,
            "flaky command".to_owned(),
            move || {
                let attempt = launch_attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    TaskResult {
                        status: if attempt == 0 {
                            BackgroundTaskStatus::Failed
                        } else {
                            BackgroundTaskStatus::Completed
                        },
                        exit_code: Some(if attempt == 0 { 1 } else { 0 }),
                        output: format!("attempt {attempt}"),
                    }
                }
            },
        );
        assert_eq!(
            events.recv().await.unwrap().snapshot.status,
            BackgroundTaskStatus::Failed
        );

        let retried = registry.retry(&id).expect("retriable task");
        assert_ne!(retried, id);
        assert_eq!(
            events.recv().await.unwrap().snapshot.status,
            BackgroundTaskStatus::Completed
        );
        assert_eq!(registry.output(&retried, 5).as_deref(), Some("attempt 1"));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn lifecycle_hook_observes_cancel_and_retry_transitions() {
        let registry = BackgroundTaskRegistry::default();
        let (lifecycle_tx, mut lifecycle_rx) = tokio::sync::mpsc::unbounded_channel();
        let cancelled_agent_id = uuid::Uuid::new_v4();
        registry
            .start_retriable_with_lifecycle(
                cancelled_agent_id,
                BackgroundTaskKind::Subagent,
                "cancelled agent".to_owned(),
                Arc::new(AgentInstructionInbox::default()),
                || async { std::future::pending::<TaskResult>().await },
                move |snapshot| {
                    let tx = lifecycle_tx.clone();
                    async move {
                        let _ = tx.send(snapshot);
                    }
                },
            )
            .unwrap();
        assert_eq!(
            lifecycle_rx.recv().await.unwrap().status,
            BackgroundTaskStatus::Running
        );
        assert_eq!(registry.snapshots()[0].agent_id, Some(cancelled_agent_id));
        assert!(registry.kill_agent(cancelled_agent_id));
        assert_eq!(
            lifecycle_rx.recv().await.unwrap().status,
            BackgroundTaskStatus::Killed
        );

        let registry = BackgroundTaskRegistry::default();
        let attempts = Arc::new(AtomicUsize::new(0));
        let launch_attempts = attempts.clone();
        let (lifecycle_tx, mut lifecycle_rx) = tokio::sync::mpsc::unbounded_channel();
        let retried_agent_id = uuid::Uuid::new_v4();
        let id = registry
            .start_retriable_with_lifecycle(
                retried_agent_id,
                BackgroundTaskKind::Subagent,
                "retried agent".to_owned(),
                Arc::new(AgentInstructionInbox::default()),
                move || {
                    let attempt = launch_attempts.fetch_add(1, Ordering::SeqCst);
                    async move {
                        TaskResult {
                            status: if attempt == 0 {
                                BackgroundTaskStatus::Failed
                            } else {
                                BackgroundTaskStatus::Completed
                            },
                            exit_code: Some(if attempt == 0 { 1 } else { 0 }),
                            output: format!("attempt {attempt}"),
                        }
                    }
                },
                move |snapshot| {
                    let tx = lifecycle_tx.clone();
                    async move {
                        let _ = tx.send(snapshot);
                    }
                },
            )
            .unwrap();
        assert_eq!(
            lifecycle_rx.recv().await.unwrap().status,
            BackgroundTaskStatus::Running
        );
        assert_eq!(
            lifecycle_rx.recv().await.unwrap().status,
            BackgroundTaskStatus::Failed
        );
        let retried = registry
            .retry_agent(retried_agent_id)
            .expect("retriable agent");
        assert_ne!(retried, id);
        assert_eq!(registry.snapshots()[0].agent_id, Some(retried_agent_id));
        assert_eq!(
            lifecycle_rx.recv().await.unwrap().status,
            BackgroundTaskStatus::Running
        );
        assert_eq!(
            lifecycle_rx.recv().await.unwrap().status,
            BackgroundTaskStatus::Completed
        );
    }

    #[tokio::test]
    async fn registry_lifecycle_observer_sees_shell_start_and_terminal_snapshot() {
        let (lifecycle_tx, mut lifecycle_rx) = tokio::sync::mpsc::unbounded_channel();
        let registry = BackgroundTaskRegistry::default().with_lifecycle_observer(move |snapshot| {
            let tx = lifecycle_tx.clone();
            async move {
                let _ = tx.send(snapshot);
            }
        });
        let id = registry.start_retriable(
            BackgroundTaskKind::Shell,
            "private command label".to_owned(),
            || async {
                TaskResult {
                    status: BackgroundTaskStatus::Completed,
                    exit_code: Some(0),
                    output: "private output".to_owned(),
                }
            },
        );

        let started = lifecycle_rx.recv().await.unwrap();
        assert_eq!(started.id, id);
        assert_eq!(started.status, BackgroundTaskStatus::Running);
        assert_eq!(started.output_bytes, 0);
        let completed = lifecycle_rx.recv().await.unwrap();
        assert_eq!(completed.id, id);
        assert_eq!(completed.status, BackgroundTaskStatus::Completed);
        assert_eq!(completed.exit_code, Some(0));
        assert_eq!(completed.output_bytes, "private output".len());
    }
}
