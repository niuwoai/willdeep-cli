use super::*;
use willdeep_core::checkpoint::{ClaimedSessionCheckpointSink, SessionCheckpointSink};

impl RuntimeSessionStore {
    pub fn archive(&self, id: uuid::Uuid) -> Result<RuntimeSession> {
        self.children
            .transaction(|_| self.archive_under_control(id))
    }

    pub(in crate::daemon) fn archive_under_control(
        &self,
        id: uuid::Uuid,
    ) -> Result<RuntimeSession> {
        self.ensure_manageable(id)?;
        self.set_archived(id, true)
    }

    pub fn unarchive(&self, id: uuid::Uuid) -> Result<RuntimeSession> {
        self.children.transaction(|_| self.set_archived(id, false))
    }

    fn set_archived(&self, id: uuid::Uuid, archived: bool) -> Result<RuntimeSession> {
        let mut sessions = self.lock()?;
        let original = sessions
            .get(&id)
            .cloned()
            .context("Runtime Session not found")?;
        if archived && original.status == RuntimeSessionStatus::Archived {
            return Ok(original);
        }
        if !archived && original.status != RuntimeSessionStatus::Archived {
            bail!("Runtime Session is not archived");
        }
        let mut updated = original.clone();
        updated.status = if archived {
            RuntimeSessionStatus::Archived
        } else {
            RuntimeSessionStatus::Idle
        };
        updated.updated_at = now();
        updated.last_error = None;
        sessions.insert(id, updated.clone());
        if let Err(error) = persist_sessions(&self.path, &sessions) {
            sessions.insert(id, original);
            return Err(error);
        }
        Ok(updated)
    }

    /// Called under the control ledger lock, which serializes enqueue and claim.
    /// The Core claim is nonblocking; an in-process TUI may hold it before
    /// consulting Runtime state, so waiting here would invert lock order.
    pub(in crate::daemon) fn claim_maintenance(
        &self,
        session_id: uuid::Uuid,
        source_turn_id: uuid::Uuid,
    ) -> Result<ClaimedSessionCheckpointSink> {
        self.ensure_manageable(session_id)?;
        let turns = self.list_turns(session_id)?;
        anyhow::ensure!(
            turns
                .iter()
                .all(|turn| turn_status_is_terminal(turn.status)),
            "Session still has unfinished work"
        );
        let source = turns.last().context("Maintenance source Turn not found")?;
        anyhow::ensure!(
            source.id == source_turn_id && source.status == RuntimeTurnStatus::Completed,
            "Maintenance proposal is stale or its source Turn did not complete"
        );
        let claim = SessionCheckpointSink {
            store: self.core.clone(),
            session_id,
        }
        .claim()
        .context("claim Session execution for maintenance")?;
        let core = self.core.load(session_id)?;
        anyhow::ensure!(
            source.message_end == Some(core.messages.len())
                && source.message_generation == core.compression_generation,
            "Session history changed since the maintenance proposal"
        );
        Ok(claim)
    }
}
