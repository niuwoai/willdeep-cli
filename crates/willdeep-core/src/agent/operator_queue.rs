use super::*;
use crate::types::Role;

pub const MAX_QUEUED_STEER_BYTES: usize = 16 * 1024;
pub type QueuedInputCommit<'a> = dyn FnMut(uuid::Uuid, &str) -> Result<(), AgentError> + 'a;

impl AgentInstructionInbox {
    pub fn with_operator_queue(&self, queue: Arc<dyn OperatorQueue>) -> Result<(), &'static str> {
        self.operator_queue
            .set(queue)
            .map_err(|_| "operator queue already registered")
    }

    /// The durable queue provider is bound only after the Runtime task has an
    /// active Turn/Task identity, so early model rounds must observe it is absent.
    pub fn has_operator_queue(&self) -> bool {
        self.operator_queue.get().is_some()
    }
}

/// The Runtime owns the durable queue and must not acknowledge a message
/// until the callback has saved it in the current conversation.
pub trait OperatorQueue: Send + Sync {
    fn deliver(&self, commit: &mut QueuedInputCommit<'_>) -> Result<(), AgentError>;
}

impl Agent {
    /// At the truncation limit only an actual steering message can keep the run
    /// open. Leave parent-only reminders pending and ignore duplicate queue ACKs.
    pub(super) fn accept_late_operator_input(
        &self,
        messages: &mut Vec<Message>,
        can_commit: bool,
        persist: &mut dyn FnMut(&[Message]) -> Result<(), AgentError>,
    ) -> Result<bool, AgentError> {
        if self
            .instruction_inbox
            .as_ref()
            .is_some_and(|inbox| inbox.has_pending_operator())
        {
            // The normal turn boundary drains this inbox before building the request.
            return Ok(true);
        }
        let before = messages.len();
        if can_commit {
            self.append_queued_operator_input(messages, persist)?;
        }
        Ok(messages.len() > before)
    }

    /// At a model boundary (including a background wait), commit one targeted
    /// queue entry under the active session's execution lock. The callback must
    /// save the candidate durably before returning. Duplicate ACKs add no text.
    pub fn append_queued_operator_input(
        &self,
        messages: &mut Vec<Message>,
        persist: &mut dyn FnMut(&[Message]) -> Result<(), AgentError>,
    ) -> Result<bool, AgentError> {
        let Some(queue) = self
            .instruction_inbox
            .as_ref()
            .and_then(|inbox| inbox.operator_queue.get())
        else {
            return Ok(false);
        };
        let mut committed = None;
        queue.deliver(&mut |id, text| {
            let mut candidate = messages.clone();
            let fresh = !candidate
                .iter()
                .any(|message| message.role == Role::User && message.runtime_turn_id == Some(id));
            if fresh {
                let mut input = Message::user(text);
                input.runtime_turn_id = Some(id);
                candidate.push(input);
            }
            persist(&candidate)?;
            if fresh {
                crate::subagent::steer_external_workers(text);
            }
            committed = Some(candidate);
            Ok(())
        })?;
        if let Some(candidate) = committed {
            *messages = candidate;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}
