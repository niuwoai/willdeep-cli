//! Runtime's durable priority-message handoff. The original row is only
//! removed after being checkpointed as a user message with its queue UUID.
use super::*;
use willdeep_core::{AgentError, MAX_QUEUED_STEER_BYTES, OperatorQueue, QueuedInputCommit, Role};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum QueuedSteer {
    Target(uuid::Uuid),
    Committing,
    Uncertain,
}

pub(in crate::daemon) struct RuntimeOperatorQueue {
    pub sessions: Arc<RuntimeSessionStore>,
    pub session_id: uuid::Uuid,
    pub turn_id: uuid::Uuid,
    pub task_id: uuid::Uuid,
}

impl OperatorQueue for RuntimeOperatorQueue {
    fn deliver(&self, commit: &mut QueuedInputCommit<'_>) -> Result<(), AgentError> {
        self.sessions
            .children
            .transaction(|ledger| {
                let sessions = self.sessions.lock()?;
                let Some(session) = sessions.get(&self.session_id) else {
                    return Ok(());
                };
                if session.active_turn_id != Some(self.turn_id)
                    || ledger
                        .control(session.id)
                        .cancelled_turns
                        .contains(&self.turn_id)
                {
                    return Ok(());
                }
                let mut turns = self.sessions.turns_lock()?;
                if !turns.get(&self.turn_id).is_some_and(|turn| {
                    turn.metadata.status == RuntimeTurnStatus::Running
                        && turn.metadata.active_task_id == Some(self.task_id)
                }) {
                    return Ok(());
                }
                let candidate = turns
                    .values()
                    .filter(|turn| super::turn_queue::is_pending(turn, session))
                    .min_by_key(|turn| (turn.metadata.queue_sequence, turn.metadata.id));
                let Some(candidate) = candidate
                    .filter(|turn| turn.queued_steer == Some(QueuedSteer::Target(self.turn_id)))
                else {
                    return Ok(());
                };
                let Some(text) = eligible_text(candidate).map(str::to_owned) else {
                    return Ok(());
                };
                let id = candidate.metadata.id;
                let mut staged = turns.clone();
                let row = staged.get_mut(&id).unwrap();
                row.queued_steer = Some(QueuedSteer::Committing);
                // A crash between the two files must not release this row for normal claim.
                row.metadata.held = true;
                persist_turns(&self.sessions.turns_path, &staged)?;
                *turns = staged;
                commit(id, &text)?;
                let mut delivered = turns.clone();
                delivered.remove(&id);
                persist_turns(&self.sessions.turns_path, &delivered)?;
                *turns = delivered;
                Ok(())
            })
            .map_err(|error| match error.downcast::<AgentError>() {
                Ok(error) => error,
                Err(error) => {
                    AgentError::Checkpoint(format!("commit queued operator input: {error:#}"))
                }
            })
    }
}

pub(super) fn persist_turns(
    path: &Path,
    turns: &HashMap<uuid::Uuid, StoredRuntimeTurn>,
) -> Result<()> {
    let mut turns = turns.values().cloned().collect::<Vec<_>>();
    turns.sort_by_key(|turn| turn.metadata.queue_sequence);
    write_json_atomic(path, &turns)
}

pub(super) fn active_steer_target(
    session: &RuntimeSession,
    turns: &HashMap<uuid::Uuid, StoredRuntimeTurn>,
) -> Option<uuid::Uuid> {
    if session.parent_session_id.is_some() || session.delegation_read_only {
        return None;
    }
    let id = session.active_turn_id?;
    let turn = turns.get(&id)?;
    let origin = turn.origin_client.as_deref()?.split(':').next()?;
    (turn.metadata.status == RuntimeTurnStatus::Running
        && turn.metadata.active_task_id.is_some()
        && turn.metadata.execution_session_id.is_none()
        && turn.team_control.is_none()
        && matches!(origin, "tui" | "web" | "desktop" | "cli" | "mobile"))
    .then_some(id)
}

pub(super) fn eligible_text(turn: &StoredRuntimeTurn) -> Option<&str> {
    let text = turn.prompt.trim();
    if turn.attachments.is_empty()
        && !text.is_empty()
        && !text.starts_with('/')
        && !text.starts_with(willdeep_runtime_protocol::ATTACHED_CONTEXT_HEADER)
        && !text.contains(willdeep_runtime_protocol::USER_MESSAGE_BOUNDARY)
        && text.len() <= MAX_QUEUED_STEER_BYTES
    {
        Some(text)
    } else {
        None
    }
}

impl RuntimeSessionStore {
    /// Runs before normal claim under the usual session/Turn locks. If the
    /// original task failed while saving, absence of proof is not a retry.
    pub(super) fn reconcile_queued_steer(
        &self,
        session_id: uuid::Uuid,
        turns: &mut HashMap<uuid::Uuid, StoredRuntimeTurn>,
    ) -> Result<()> {
        let unsettled = turns
            .values()
            .filter(|turn| {
                turn.metadata.session_id == session_id
                    && turn.queued_steer == Some(QueuedSteer::Committing)
            })
            .map(|turn| turn.metadata.id)
            .collect::<Vec<_>>();
        if unsettled.is_empty() {
            return Ok(());
        }
        let core = self
            .core
            .load(session_id)
            .context("read committed queued-input receipts")?;
        let mut updated = turns.clone();
        for id in unsettled {
            if core
                .messages
                .iter()
                .any(|message| message.role == Role::User && message.runtime_turn_id == Some(id))
            {
                updated.remove(&id);
            } else if let Some(row) = updated.get_mut(&id) {
                row.queued_steer = Some(QueuedSteer::Uncertain);
            }
        }
        persist_turns(&self.turns_path, &updated)?;
        *turns = updated;
        Ok(())
    }
}
