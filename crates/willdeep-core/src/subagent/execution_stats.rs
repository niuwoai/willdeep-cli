//! Local, task-level observations, separate from the model-call ledger.

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::usage_ledger::{ClientKind, UsageLedgerScope, now_millis};
use crate::{AgentError, AgentEvent, SubagentLifecycleStatus};

pub use super::execution_failure::FailureReason;

pub const EXECUTION_STATS_DIR: &str = "subagents";
const MAX_LABEL_CHARS: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Completed,
    Partial,
    Blocked,
    Cancelled,
    Failed,
    TimedOut,
    Interrupted,
}

impl From<SubagentLifecycleStatus> for ExecutionStatus {
    fn from(status: SubagentLifecycleStatus) -> Self {
        match status {
            SubagentLifecycleStatus::Completed => Self::Completed,
            SubagentLifecycleStatus::Partial => Self::Partial,
            SubagentLifecycleStatus::Blocked => Self::Blocked,
            SubagentLifecycleStatus::Cancelled => Self::Cancelled,
            SubagentLifecycleStatus::Failed => Self::Failed,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SubagentExecution {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub label: String,
    pub profile: Option<String>,
    pub model: Option<String>,
    pub client: ClientKind,
    pub status: ExecutionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<FailureReason>,
    pub finished_at_ms: u64,
    pub turns: Option<u64>,
    pub compressions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_recovery_attempts: Option<u64>,
    pub elapsed_ms: Option<u64>,
}

/// Validate only the recorded ID; older specialized profiles are distinct roles.
pub fn execution_profile(id: &str) -> Option<String> {
    crate::agent_definition::valid_id(id).then(|| id.to_owned())
}

pub fn execution_label(label: &str) -> String {
    // The task label may have been derived from a prompt. Keep only a short,
    // single-line, redacted label; never copy the full dispatch or report.
    crate::judge::redact_credentials(label)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_LABEL_CHARS)
        .collect()
}

#[derive(Default)]
pub(super) struct ExecutionMetrics {
    turns: AtomicU64,
    compressions: AtomicU64,
    pub(super) stream_recovery_attempts: std::sync::Arc<AtomicU64>,
    timed_out: AtomicBool,
    failure_reason: Mutex<Option<FailureReason>>,
    // One slot per run, independent of model text and the optional usage ledger.
    pub(super) terminal_check: Mutex<Option<willdeep_runtime_protocol::agent_team::WorkerCheck>>,
    model: Mutex<Option<String>>,
}

impl ExecutionMetrics {
    pub(super) fn observe(&self, event: &AgentEvent) {
        match event {
            AgentEvent::ModelRequestStarted => {
                self.turns.fetch_add(1, Ordering::Relaxed);
            }
            AgentEvent::CompressionCompleted { .. } => {
                self.compressions.fetch_add(1, Ordering::Relaxed);
            }
            AgentEvent::Usage {
                model: Some(model), ..
            }
            | AgentEvent::AssistantText {
                model: Some(model), ..
            } => {
                *self.model.lock().unwrap_or_else(|error| error.into_inner()) = Some(model.clone());
            }
            _ => {}
        }
    }

    pub(super) fn mark_timeout(&self) {
        self.timed_out.store(true, Ordering::Relaxed);
    }

    pub(super) fn record_failure(&self, error: &AgentError) {
        *self
            .failure_reason
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = FailureReason::from_error(error);
    }
}

pub(super) struct ExecutionTimer {
    started: Instant,
    pub(super) metrics: std::sync::Arc<ExecutionMetrics>,
}

impl Default for ExecutionTimer {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            metrics: Default::default(),
        }
    }
}

pub(super) struct ExecutionObservation {
    scope: UsageLedgerScope,
    row: SubagentExecution,
    timer: Option<ExecutionTimer>,
}

impl ExecutionObservation {
    pub(super) fn new(
        scope: &UsageLedgerScope,
        id: Uuid,
        agent_id: Uuid,
        label: &str,
        profile: &str,
        model: Option<String>,
        timer: Option<ExecutionTimer>,
    ) -> Self {
        Self {
            scope: scope.clone(),
            row: SubagentExecution {
                id,
                agent_id,
                label: execution_label(label),
                profile: Some(profile.to_owned()),
                model,
                client: scope.context().client,
                status: ExecutionStatus::Cancelled,
                failure_reason: None,
                finished_at_ms: 0,
                turns: None,
                compressions: None,
                stream_recovery_attempts: None,
                elapsed_ms: None,
            },
            timer,
        }
    }

    pub(super) fn settle(
        &mut self,
        status: ExecutionStatus,
        elapsed_ms: Option<u64>,
        finished_at_ms: Option<u64>,
        failure_reason: Option<FailureReason>,
    ) {
        self.row.status = status;
        self.row.failure_reason = failure_reason;
        self.row.elapsed_ms = elapsed_ms;
        self.persist(finished_at_ms);
    }

    fn persist(&mut self, finished_at_ms: Option<u64>) {
        if self.row.finished_at_ms != 0 {
            return;
        }
        self.row.finished_at_ms = finished_at_ms.unwrap_or_else(now_millis);
        if let Some(timer) = self.timer.take() {
            if self.row.status == ExecutionStatus::Failed
                && timer.metrics.timed_out.load(Ordering::Relaxed)
            {
                self.row.status = ExecutionStatus::TimedOut;
            }
            if self.row.status == ExecutionStatus::Failed && self.row.failure_reason.is_none() {
                self.row.failure_reason = *timer
                    .metrics
                    .failure_reason
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
            }
            if let Some(model) = timer
                .metrics
                .model
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take()
            {
                self.row.model = Some(model);
            }
            self.row.turns = Some(timer.metrics.turns.load(Ordering::Relaxed));
            self.row.compressions = Some(timer.metrics.compressions.load(Ordering::Relaxed));
            self.row.stream_recovery_attempts = Some(
                timer
                    .metrics
                    .stream_recovery_attempts
                    .load(Ordering::Relaxed),
            );
            self.row
                .elapsed_ms
                .get_or_insert_with(|| timer.started.elapsed().as_millis() as u64);
        }
        if self.row.status == ExecutionStatus::TimedOut {
            self.row.failure_reason = Some(FailureReason::ExecutionTimeout);
        }
        if let Err(error) = append_execution(self.scope.directory(), &self.row) {
            eprintln!(
                "warning: subagent_execution_stats_write_failed run_id={} error={error}",
                self.row.id
            );
        }
    }
}

impl Drop for ExecutionObservation {
    fn drop(&mut self) {
        // Dropping the foreground future (e.g., parent cancellation) still
        // records an execution, but never calls it successful.
        self.persist(None);
    }
}

fn append_execution(ledger_dir: &Path, row: &SubagentExecution) -> std::io::Result<()> {
    let timestamp = crate::usage_ledger::format_ts(row.finished_at_ms);
    let directory = ledger_dir.join(EXECUTION_STATS_DIR);
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("{}.jsonl", &timestamp[..7]));
    let mut line = serde_json::to_vec(row)?;
    line.push(b'\n');
    if line.len() >= crate::usage_ledger::MAX_LINE_BYTES {
        return Err(std::io::Error::other(
            "subagent execution record exceeds line limit",
        ));
    }
    // Keep even a short write and its retry contiguous across worker processes.
    // Closing the file releases the lock on all return paths.
    let mut options = std::fs::OpenOptions::new();
    // Windows requires read or write access to lock an append handle.
    options.create(true).append(true).read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(&path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other(
            "subagent execution shard is not a file",
        ));
    }
    file.lock()?;
    file.write_all(&line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage_ledger::{Execution, UsageLedgerContext, UsageLedgerSink};

    #[test]
    fn records_attempts_and_compressions_separately_and_settles_once() {
        let directory =
            std::env::temp_dir().join(format!("willdeep-execution-test-{}", Uuid::new_v4()));
        let scope = UsageLedgerScope::new(
            UsageLedgerSink::spawn(&directory),
            UsageLedgerContext::new(ClientKind::Tui, Execution::InProcess),
        );
        let id = Uuid::new_v4();
        let timer = ExecutionTimer::default();
        timer.metrics.observe(&AgentEvent::TurnStarted { turn: 1 });
        timer.metrics.observe(&AgentEvent::ModelRequestStarted);
        timer.metrics.observe(&AgentEvent::TurnStarted { turn: 1 });
        timer.metrics.observe(&AgentEvent::ModelRequestStarted);
        timer.metrics.observe(&AgentEvent::CompressionStarted {
            estimated_tokens: 100,
        });
        timer.metrics.observe(&AgentEvent::CompressionCompleted {
            estimated_tokens: 10,
            dropped_messages: 0,
        });
        let mut observation = ExecutionObservation::new(
            &scope,
            id,
            id,
            "Inspect\n  records",
            "scout",
            None,
            Some(timer),
        );
        observation.settle(ExecutionStatus::Completed, Some(4200), None, None);
        drop(observation);
        drop(ExecutionObservation::new(
            &scope,
            Uuid::new_v4(),
            id,
            "cancelled",
            "scout",
            None,
            None,
        ));
        let rows: Vec<SubagentExecution> = std::fs::read_dir(directory.join(EXECUTION_STATS_DIR))
            .unwrap()
            .flat_map(|file| {
                std::fs::read_to_string(file.unwrap().path())
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(rows.len(), 2);
        let done = rows.iter().find(|row| row.id == id).unwrap();
        assert_eq!(
            (done.turns, done.compressions, done.elapsed_ms),
            (Some(2), Some(1), Some(4200))
        );
        assert_eq!(done.client, ClientKind::Tui);
        assert_eq!(done.stream_recovery_attempts, Some(0));
        assert_eq!(done.label, "Inspect records");
        assert!(
            rows.iter()
                .any(|row| row.status == ExecutionStatus::Cancelled && row.elapsed_ms.is_none())
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}
