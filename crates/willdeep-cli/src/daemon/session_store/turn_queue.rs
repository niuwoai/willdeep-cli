use super::queue_steer::{QueuedSteer, eligible_text};
use super::*;
use willdeep_runtime_protocol::{QueueAction, QueuedTurnMessage, UpdateTurnQueueParams};

const MAX_QUEUE_PROMPT_BYTES: usize = 1024 * 1024;

pub(in crate::daemon) fn publish_turn_submission(
    state: &ServerState,
    turn: RuntimeTurn,
    created: bool,
    title_changed: bool,
) -> RuntimeTurn {
    let session_id = turn.session_id;
    if created {
        let notification = (|| -> Result<()> {
            let session = state
                .sessions
                .get(session_id)?
                .context("Runtime Session not found")?;
            state.events.append(
                "turn.queued",
                format!(
                    "session_id={session_id} agent_id={} turn_id={}",
                    session.root_agent_id, turn.id
                ),
            )?;
            Ok(())
        })();
        if let Err(error) = notification {
            eprintln!("notify submitted Turn {}: {error:#}", turn.id);
        }
        if let Err(error) = state.tasks.schedule_session(session_id) {
            eprintln!("schedule submitted Turn {}: {error:#}", turn.id);
        }
    }
    if title_changed
        && let Err(error) = state
            .events
            .append("session.renamed", format!("session_id={session_id}"))
    {
        eprintln!("notify automatic title for Session {session_id}: {error:#}");
    }
    match state.sessions.get_turn(turn.id) {
        Ok(current) => current.unwrap_or(turn),
        Err(error) => {
            eprintln!("read submitted Turn {} after commit: {error:#}", turn.id);
            turn
        }
    }
}

impl RuntimeSessionStore {
    pub(crate) fn queued_messages(&self, session_id: uuid::Uuid) -> Result<Vec<QueuedTurnMessage>> {
        let sessions = self.lock()?;
        let session = sessions
            .get(&session_id)
            .context("Runtime Session not found")?;
        let turns = self.turns_lock()?;
        Ok(pending_snapshot(&turns, session))
    }

    /// Use the same lock order as claim_next. Persist a copy before publishing it,
    /// so a failed write leaves pending messages and their order intact in memory.
    pub(crate) fn update_turn_queue(
        &self,
        params: &UpdateTurnQueueParams,
    ) -> Result<Vec<QueuedTurnMessage>> {
        let sessions = self.lock()?;
        let session = sessions
            .get(&params.session_id)
            .context("Runtime Session not found")?;
        if session.status == RuntimeSessionStatus::Archived {
            bail!("Runtime Session is archived");
        }
        anyhow::ensure!(
            !(session.delegation_read_only || session.parent_session_id.is_some())
                || params.action != QueueAction::RunIndependently,
            "read-only child Sessions cannot run independent execution lanes"
        );
        let mut turns = self.turns_lock()?;
        let mut updated = turns.clone();
        let mut pending = updated
            .values()
            .filter(|turn| is_pending(turn, session))
            .map(|turn| (turn.metadata.queue_sequence, turn.metadata.id))
            .collect::<Vec<_>>();
        pending.sort();
        let id = if params.action == QueueAction::Clear {
            None
        } else {
            let id = params
                .message_id
                .context("Queue action needs a message_id")?;
            if !pending.iter().any(|(_, pending_id)| *pending_id == id) {
                bail!("Queued message no longer exists in this session or has started");
            }
            Some(id)
        };
        if pending.iter().any(|(_, key)| {
            id.is_none_or(|id| id == *key)
                && updated[key].queued_steer == Some(QueuedSteer::Committing)
        }) {
            return Err(queue_steer::QueuedInputCommitting.into());
        }
        match params.action {
            QueueAction::Edit => {
                let turn = updated.get_mut(&id.unwrap()).unwrap();
                anyhow::ensure!(
                    turn.queued_steer != Some(QueuedSteer::Uncertain),
                    "cannot edit a queued message whose delivery is uncertain"
                );
                anyhow::ensure!(
                    !turn.replay_existing_user_message,
                    "cannot edit a recovered message already saved in the conversation"
                );
                let expected = params
                    .expected_text
                    .as_deref()
                    .context("Queue edit needs expected_text")?;
                let original = editable_text(&turn.prompt)
                    .context("Legacy queue context cannot be edited safely")?;
                if original != expected {
                    bail!("Queued message changed; refresh before editing");
                }
                let text = params.text.as_deref().context("Queue edit needs text")?;
                if text.len() > MAX_QUEUE_PROMPT_BYTES {
                    bail!("Turn prompt exceeds 1 MiB");
                }
                if text.trim().is_empty() && turn.attachments.is_empty() {
                    bail!("Message text is empty");
                }
                let start = original.as_ptr() as usize - turn.prompt.as_ptr() as usize;
                let end = start + original.len();
                let replacement =
                    format!("{}{}{}", &turn.prompt[..start], text, &turn.prompt[end..]);
                if replacement.len() > MAX_QUEUE_PROMPT_BYTES {
                    bail!("Turn prompt exceeds 1 MiB");
                }
                turn.prompt = replacement;
                if matches!(turn.queued_steer, Some(QueuedSteer::Target(_))) {
                    turn.queued_steer = None;
                }
                turn.metadata.independent_override = false;
            }
            QueueAction::Remove | QueueAction::Clear => {
                for (_, pending_id) in &pending {
                    if id.is_some_and(|id| id != *pending_id) {
                        continue;
                    }
                    let turn = updated.get_mut(pending_id).unwrap();
                    turn.metadata.status = RuntimeTurnStatus::Cancelled;
                    turn.metadata.completed_at = Some(now());
                }
            }
            QueueAction::SendNow | QueueAction::RunIndependently => {
                let id = id.unwrap();
                let target = if params.action == QueueAction::SendNow
                    && eligible_text(&updated[&id]).is_some()
                {
                    queue_steer::active_steer_target(session, &updated)
                } else {
                    None
                };
                // Only the latest priority selection may be inserted into the
                // active turn. Older selections remain normal queued input.
                for turn in updated
                    .values_mut()
                    .filter(|turn| turn.metadata.session_id == session.id)
                {
                    if matches!(turn.queued_steer, Some(QueuedSteer::Target(_))) {
                        turn.queued_steer = None;
                    }
                }
                updated.get_mut(&id).unwrap().queued_steer = target.map(QueuedSteer::Target);
                // 空闲时主动入队的消息到这里才参与调度；普通待发消息本来就没暂缓。
                updated.get_mut(&id).unwrap().metadata.held = false;
                updated.get_mut(&id).unwrap().metadata.independent_requested = true;
                updated.get_mut(&id).unwrap().metadata.independent_override =
                    params.action == QueueAction::RunIndependently;
                // Explicit send-now precedes internal wakeups too, matching Mac.
                let mut slots = updated
                    .values()
                    .filter(|turn| is_unclaimed(turn, session))
                    .map(|turn| (turn.metadata.queue_sequence, turn.metadata.id))
                    .collect::<Vec<_>>();
                slots.sort();
                let mut order = slots.iter().map(|(_, id)| *id).collect::<Vec<_>>();
                order.retain(|pending_id| *pending_id != id);
                order.insert(0, id);
                for ((sequence, _), pending_id) in slots.iter().zip(order) {
                    updated
                        .get_mut(&pending_id)
                        .unwrap()
                        .metadata
                        .queue_sequence = *sequence;
                }
            }
        }
        persist_turns(&self.turns_path, &updated)?;
        *turns = updated;
        Ok(pending_snapshot(&turns, session))
    }
}

fn pending_snapshot(turns: &TurnRecords, session: &RuntimeSession) -> Vec<QueuedTurnMessage> {
    let mut pending = turns
        .values()
        .filter(|turn| is_pending(turn, session))
        .collect::<Vec<_>>();
    pending.sort_by_key(|turn| (turn.metadata.queue_sequence, turn.metadata.id));
    pending.into_iter().map(queued_message).collect()
}

pub(super) fn queued_message(turn: &StoredRuntimeTurn) -> QueuedTurnMessage {
    let text = editable_text(&turn.prompt);
    let delivery_uncertain = matches!(
        turn.queued_steer,
        Some(QueuedSteer::Committing | QueuedSteer::Uncertain)
    );
    QueuedTurnMessage {
        priority_requested: turn.metadata.independent_requested,
        independence_confirmed: turn.metadata.independent_override,
        held: turn.metadata.held,
        id: turn.metadata.id,
        session_id: turn.metadata.session_id,
        text: text.unwrap_or_default().to_owned(),
        can_edit: text.is_some() && !delivery_uncertain && !turn.replay_existing_user_message,
        delivery_uncertain,
        text_preview: text.unwrap_or_default().chars().take(240).collect(),
        image_count: turn
            .attachments
            .iter()
            .filter(|a| matches!(a, willdeep_core::MessageAttachment::Image { .. }))
            .count(),
        text_attachment_count: turn
            .attachments
            .iter()
            .filter(|a| matches!(a, willdeep_core::MessageAttachment::Text { .. }))
            .count(),
    }
}

pub(super) fn is_pending(turn: &StoredRuntimeTurn, session: &RuntimeSession) -> bool {
    is_unclaimed(turn, session)
        && turn.team_control.is_none()
        && !turn.origin_client.as_deref().is_some_and(|origin| {
            origin.starts_with(super::super::control_api::peer_sessions::WAKE_ORIGIN)
                || origin.starts_with(super::super::goal_resume::ORIGIN_PREFIX)
                || super::super::child_sessions::is_host_origin(Some(origin))
                || origin == super::super::session_maintenance::COMPRESSION_ORIGIN
        })
}

fn is_unclaimed(turn: &StoredRuntimeTurn, session: &RuntimeSession) -> bool {
    turn.metadata.session_id == session.id
        && turn.metadata.status == RuntimeTurnStatus::Queued
        && session.active_turn_id != Some(turn.metadata.id)
}

pub(super) fn editable_text(prompt: &str) -> Option<&str> {
    if prompt
        .trim_start()
        .starts_with(willdeep_runtime_protocol::ATTACHED_CONTEXT_HEADER)
        && willdeep_core::conversation::user_authored_text(prompt).is_none()
    {
        return None;
    }
    Some(willdeep_core::conversation::visible_user_text(prompt))
}
