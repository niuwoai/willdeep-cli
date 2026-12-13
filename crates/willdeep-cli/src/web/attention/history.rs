//! A finished reply without verified changes remains partial in the transcript.
//! Only the Web attention projection can omit it, and only with positive evidence
//! that this turn has no outstanding action. Never rewrite recovery state.

use super::super::{FileStamp, runtime_output_payload};
use super::*;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use willdeep_core::{Role, Session, checkpoint::CheckpointStatus, conversation::StepStatus};
use willdeep_runtime_protocol::{EventListParams, RuntimeEvent};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Candidate {
    session: Uuid,
    task: Uuid,
    turn: Uuid,
    sequence: u64,
    generation: u64,
    start: usize,
    end: usize,
}

impl Candidate {
    fn new(task: &RuntimeTask, turn: &RuntimeTurn) -> Option<Self> {
        if task.status != TaskStatus::Partial
            || task.completed_at.is_none()
            || task.failure_domain.is_some()
            || task.exit_code.is_some_and(|code| code != 0)
            || task.event_start_sequence == 0
            || turn.session_id != task.session_id?
            || turn.id != task.turn_id?
            || turn.active_task_id != Some(task.id)
            || turn.status != TurnStatus::Partial
            || turn.completed_at.is_none()
            || turn
                .execution_session_id
                .is_some_and(|id| id != turn.session_id)
        {
            return None;
        }
        Some(Self {
            session: turn.session_id,
            task: task.id,
            turn: turn.id,
            sequence: task.event_start_sequence,
            generation: turn.message_generation,
            start: turn.message_start?,
            end: turn.message_end?,
        })
    }

    // No open work in the checkpoint is necessary but insufficient. Require
    // a successful Runtime receipt for every tool result before omitting it.
    fn expected_receipts(&self, session: &Session) -> Option<HashSet<String>> {
        let checkpoint = session.execution_checkpoint.as_ref()?;
        if session.id != self.session
            || session.compression_generation != self.generation
            || session.messages.len() != self.end
            || session.goal.is_some()
            || session.goal_state.is_some()
            || session.current_plan.as_ref().is_some_and(|plan| {
                plan.steps
                    .iter()
                    .any(|step| !matches!(step.status, StepStatus::Done | StepStatus::Skipped))
            })
            || checkpoint.status != CheckpointStatus::Partial
            || checkpoint.completion_scope_uncertain
            || checkpoint.completion_patch.is_some()
            || !checkpoint.required_verifications.is_empty()
            || !checkpoint.verification_evidence.is_empty()
        {
            return None;
        }
        let messages = session.messages.get(self.start..self.end)?;
        if !messages
            .iter()
            .any(|m| m.runtime_turn_id == Some(self.turn))
            || !messages.last().is_some_and(|m| {
                m.role == Role::Assistant && m.tool_calls.is_empty() && !m.content.trim().is_empty()
            })
        {
            return None;
        }
        // New input inherits unknown effects from older checkpoints. They stay
        // available for recovery, but must not be charged to every later reply.
        let mut pending = HashSet::new();
        let mut receipts = HashSet::new();
        for message in messages {
            if message.runtime_turn_id.is_some_and(|id| id != self.turn) {
                return None;
            }
            for call in &message.tool_calls {
                if checkpoint.pending_call_ids.contains(&call.id)
                    || !pending.insert(call.id.as_str())
                {
                    return None;
                }
            }
            if message.role == Role::Tool {
                let id = message.tool_call_id.as_ref()?;
                if !pending.remove(id.as_str()) || !receipts.insert(id.clone()) {
                    return None;
                }
            }
        }
        let historical = checkpoint.pending_call_ids.iter().all(|id| {
            session.messages[..self.start]
                .iter()
                .any(|m| m.tool_calls.iter().any(|call| &call.id == id))
        });
        (pending.is_empty() && historical).then_some(receipts)
    }

    fn output(&self, event: &RuntimeEvent, receipts: &mut HashSet<String>) -> Option<bool> {
        if event.kind != "task.output" || event.sequence <= self.sequence {
            return None;
        }
        let (prefix, _) = event.message.split_once(' ')?;
        if prefix.strip_prefix("task_id=")?.parse::<Uuid>().ok()? != self.task {
            return None;
        }
        let Some(output) = runtime_output_payload(&event.message) else {
            return Some(false);
        };
        match output["type"].as_str() {
            Some("tool_completed") => {
                let ok = output["is_error"] == false
                    && output["id"].as_str().is_some_and(|id| receipts.remove(id));
                (!ok).then_some(false)
            }
            Some("partial") => Some(
                receipts.is_empty()
                    && output["stop_reason"] == "unverified"
                    && output["session_id"] == self.session.to_string()
                    && output["execution_session_id"] == self.session.to_string(),
            ),
            Some("completed") => Some(false),
            _ => None,
        }
    }

    // The Task DTO has no stop reason. Use the daemon's indexed event cursor,
    // with the same scan bound as task diagnostics. Never parse reply prose.
    async fn unverified(&self, home: &Path, mut receipts: HashSet<String>) -> Option<bool> {
        let client = crate::daemon::desktop_event_client(home).ok()?;
        let mut after = self.sequence - 1;
        for _ in 0..5 {
            let events = client
                .events(&EventListParams {
                    after,
                    limit: 1_000,
                })
                .await
                .ok()?
                .into_result()
                .ok()?;
            if after == self.sequence - 1
                && !events.first().is_some_and(|event| {
                    event.sequence == self.sequence
                        && event.kind == "task.queued"
                        && event.message == format!("task_id={}", self.task)
                })
            {
                return Some(false);
            }
            if let Some(result) = events
                .iter()
                .find_map(|event| self.output(event, &mut receipts))
            {
                return Some(result);
            }
            if events.len() < 1_000 {
                break;
            }
            after = events.last()?.sequence;
        }
        Some(false)
    }

    async fn nonblocking(self, home: &Path) -> Option<Uuid> {
        // Polls in both views share only the verdict, never transcript or event
        // content. Live status and gates are checked again on every request.
        type Cache = HashMap<(PathBuf, Candidate), (FileStamp, bool)>;
        static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);
        let store = SessionStore::new(home);
        let path = store.path(self.session);
        let stamp = FileStamp::of(&tokio::fs::metadata(&path).await.ok()?);
        let key = (path, self);
        if let Some((saved, result)) = CACHE.lock().ok()?.get(&key).copied()
            && saved == stamp
        {
            return result.then_some(self.task);
        }
        let receipts = tokio::task::spawn_blocking(move || {
            let session = store.load(self.session).ok()?;
            Some(self.expected_receipts(&session))
        })
        .await
        .ok()??;
        let result = match receipts {
            None => false,
            Some(receipts) => {
                tokio::time::timeout(Duration::from_secs(2), self.unverified(home, receipts))
                    .await
                    .ok()??
            }
        };
        let mut cache = CACHE.lock().ok()?;
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(key, (stamp, result));
        result.then_some(self.task)
    }
}

fn candidates(
    snapshot: &RemoteAttentionSnapshot,
    latest: &HashMap<Uuid, Option<RuntimeTurn>>,
    timestamp: u64,
) -> Vec<Candidate> {
    let idle = snapshot
        .sessions
        .iter()
        .filter(|session| session.status == SessionStatus::Idle && session.active_turn_id.is_none())
        .map(|session| session.id)
        .collect::<HashSet<_>>();
    let gated = snapshot
        .approvals
        .iter()
        .map(|gate| gate.task_id)
        .chain(snapshot.questions.iter().map(|gate| gate.task_id))
        .collect::<HashSet<_>>();
    snapshot
        .tasks
        .iter()
        .filter_map(|task| {
            let id = task.session_id?;
            if task.status != TaskStatus::Partial
                || !idle.contains(&id)
                || gated.contains(&task.id)
                || !tui_bridge::runtime_task_visible(task, timestamp)
            {
                return None;
            }
            Candidate::new(task, latest.get(&id)?.as_ref()?)
        })
        .collect()
}

pub(super) async fn exclude_nonblocking(
    home: &Path,
    snapshot: &mut RemoteAttentionSnapshot,
    latest: &HashMap<Uuid, Option<RuntimeTurn>>,
    timestamp: u64,
) {
    let quiet = futures_util::stream::iter(candidates(snapshot, latest, timestamp))
        .map(|candidate| candidate.nonblocking(home))
        .buffer_unordered(LATEST_TURN_CONCURRENCY)
        .filter_map(futures_util::future::ready)
        .collect::<HashSet<_>>()
        .await;
    exclude(snapshot, &quiet);
}

fn exclude(snapshot: &mut RemoteAttentionSnapshot, quiet: &HashSet<Uuid>) {
    if !quiet.is_empty() {
        // Keep the original supersession barrier when removing a latest task.
        let previous = tui_bridge::superseded_runtime_tasks(&snapshot.tasks);
        snapshot
            .tasks
            .retain(|task| !quiet.contains(&task.id) && !previous.contains(&task.id));
    }
}

#[cfg(test)]
mod tests;
