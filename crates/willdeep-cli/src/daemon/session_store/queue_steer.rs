//! Runtime's durable priority-message handoff. A Core checkpoint with the
//! queue UUID lets the original row be replaced by a submission receipt.
use super::*;
use willdeep_core::{AgentError, MAX_QUEUED_STEER_BYTES, OperatorQueue, QueuedInputCommit, Role};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum QueuedSteer {
    Target(uuid::Uuid),
    Committing,
    Uncertain,
}

#[derive(Debug, thiserror::Error)]
#[error("queued message {0} was already delivered into the conversation")]
pub(crate) struct QueuedInputAlreadyDelivered(pub(super) uuid::Uuid);

#[derive(Debug, thiserror::Error)]
#[error("a queued message is awaiting its in-turn receipt")]
pub(crate) struct QueuedInputCommitting;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) struct QueuedInputReceipt {
    queue_message_id: uuid::Uuid,
    pub(super) session_id: uuid::Uuid,
    request_id: uuid::Uuid,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum StoredTurnRecord<T> {
    Receipt(QueuedInputReceipt),
    Turn(T),
}

#[derive(Clone, Default)]
pub(super) struct TurnRecords {
    pub(super) turns: HashMap<uuid::Uuid, StoredRuntimeTurn>,
    pub(super) receipts: HashMap<(uuid::Uuid, uuid::Uuid), QueuedInputReceipt>,
}

impl std::ops::Deref for TurnRecords {
    type Target = HashMap<uuid::Uuid, StoredRuntimeTurn>;

    fn deref(&self) -> &Self::Target {
        &self.turns
    }
}

impl std::ops::DerefMut for TurnRecords {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.turns
    }
}

impl TurnRecords {
    pub(super) fn insert_receipt(&mut self, receipt: QueuedInputReceipt) {
        self.receipts
            .insert((receipt.session_id, receipt.request_id), receipt);
    }

    pub(super) fn reject_delivered(
        &self,
        session_id: uuid::Uuid,
        request_id: uuid::Uuid,
    ) -> Result<()> {
        if let Some(receipt) = self.receipts.get(&(session_id, request_id)) {
            return Err(QueuedInputAlreadyDelivered(receipt.queue_message_id).into());
        }
        Ok(())
    }

    fn record_delivery(&mut self, id: uuid::Uuid) {
        let turn = self.turns.remove(&id).expect("staged queue row is locked");
        self.insert_receipt(QueuedInputReceipt {
            queue_message_id: id,
            session_id: turn.metadata.session_id,
            request_id: turn.metadata.request_id,
        });
    }
}

pub(in crate::daemon) struct RuntimeOperatorQueue {
    pub sessions: Arc<RuntimeSessionStore>,
    pub session_id: uuid::Uuid,
    pub turn_id: uuid::Uuid,
    pub task_id: uuid::Uuid,
}

impl OperatorQueue for RuntimeOperatorQueue {
    fn deliver(&self, commit: &mut QueuedInputCommit<'_>) -> Result<(), AgentError> {
        let mut checkpoint_saved = false;
        let result = self.sessions.children.transaction(|ledger| {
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
                .filter(|turn| !turn.metadata.held && super::turn_queue::is_pending(turn, session))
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
            let directory_sync = write_turns(&self.sessions.turns_path, &staged)?;
            *turns = staged;
            directory_sync.context("sync staged queued operator input")?;
            commit(id, &text)?;
            checkpoint_saved = true;
            let mut delivered = turns.clone();
            delivered.record_delivery(id);
            persist_turns(&self.sessions.turns_path, &delivered)?;
            *turns = delivered;
            Ok(())
        });
        match result {
            Err(error) if checkpoint_saved => {
                // The Agent must keep the saved message. A staged row whose
                // receipt could not be finalized can be reconciled from Core.
                eprintln!(
                    "finalize queued operator input in Session {}: {error:#}",
                    self.session_id
                );
                Ok(())
            }
            result => result.map_err(|error| match error.downcast::<AgentError>() {
                Ok(error) => error,
                Err(error) => {
                    AgentError::Checkpoint(format!("commit queued operator input: {error:#}"))
                }
            }),
        }
    }
}

pub(super) fn load_turns(path: &Path) -> Result<TurnRecords> {
    let mut records = TurnRecords::default();
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(records),
        Err(error) => return Err(error).context("read Runtime Turn records"),
    };
    let mut turns = Vec::new();
    for record in serde_json::from_slice::<Vec<StoredTurnRecord<Box<StoredRuntimeTurn>>>>(&bytes)
        .context("parse Runtime Turn records")?
    {
        match record {
            StoredTurnRecord::Receipt(receipt) => records.insert_receipt(receipt),
            StoredTurnRecord::Turn(turn) => turns.push(*turn),
        }
    }
    turns.sort_by_key(|turn| (turn.metadata.created_at, turn.metadata.id));
    for (index, mut turn) in turns.into_iter().enumerate() {
        if turn.metadata.queue_sequence == 0 {
            turn.metadata.queue_sequence = index as u64 + 1;
        }
        records.insert(turn.metadata.id, turn);
    }
    Ok(records)
}

pub(super) fn persist_turns(path: &Path, records: &TurnRecords) -> Result<()> {
    if let Err(error) = write_turns(path, records)? {
        eprintln!("sync Runtime Turn directory after commit: {error}");
    }
    Ok(())
}

// An outer error leaves the old file intact. Once replaced, callers must publish
// the new state even when the directory sync reports uncertain durability.
fn write_turns(path: &Path, records: &TurnRecords) -> Result<std::io::Result<()>> {
    let mut turns = records.values().collect::<Vec<_>>();
    turns.sort_by_key(|turn| (turn.metadata.queue_sequence, turn.metadata.id));
    let mut receipts = records.receipts.values().copied().collect::<Vec<_>>();
    receipts.sort_by_key(|receipt| receipt.queue_message_id);
    let rows = turns
        .into_iter()
        .map(StoredTurnRecord::Turn)
        .chain(receipts.into_iter().map(StoredTurnRecord::Receipt))
        .collect::<Vec<_>>();
    let data = serde_json::to_vec_pretty(&rows)?;
    #[cfg(unix)]
    let parent = {
        let directory = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let parent = std::fs::File::open(directory).context("open Runtime Turn directory")?;
        parent
            .sync_all()
            .context("sync Runtime Turn directory before commit")?;
        parent
    };
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    write_private(&temporary, &data)?;
    if let Err(error) = super::super::child_sessions::replace_state_file(&temporary, path) {
        if let Err(cleanup) = std::fs::remove_file(&temporary) {
            eprintln!("clean up uncommitted Runtime Turn file: {cleanup}");
        }
        return Err(error).context("replace Runtime Turn records");
    }
    #[cfg(unix)]
    return Ok(parent.sync_all());
    #[cfg(not(unix))]
    Ok(Ok(()))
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

pub(super) fn recover_queued_steers(
    core: &willdeep_core::SessionStore,
    turns: &mut TurnRecords,
) -> bool {
    let mut changed = false;
    let mut unsettled = HashMap::<_, Vec<_>>::new();
    for turn in turns.values_mut() {
        match turn.queued_steer {
            // Restart ended the targeted execution, even if its Turn ID is replayed.
            Some(QueuedSteer::Target(_)) => {
                turn.queued_steer = None;
                changed = true;
            }
            Some(QueuedSteer::Committing) => unsettled
                .entry(turn.metadata.session_id)
                .or_default()
                .push(turn.metadata.id),
            _ => {}
        }
    }
    for (session_id, ids) in unsettled {
        changed |= reconcile_receipts(core, session_id, &ids, turns);
    }
    changed
}

// A readable snapshot proves delivery by message ID. With no proof, preserve the
// held row for a manual decision. Unreadable snapshots leave the handoff pending.
fn reconcile_receipts(
    core: &willdeep_core::SessionStore,
    session_id: uuid::Uuid,
    ids: &[uuid::Uuid],
    records: &mut TurnRecords,
) -> bool {
    let snapshot = match core.load(session_id) {
        Ok(snapshot) => Some(snapshot),
        Err(willdeep_core::session::SessionError::Io(error))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            None
        }
        Err(error) => {
            eprintln!("read queued-input receipts in Session {session_id}: {error}");
            return false;
        }
    };
    for &id in ids {
        if snapshot.as_ref().is_some_and(|session| {
            session
                .messages
                .iter()
                .any(|message| message.role == Role::User && message.runtime_turn_id == Some(id))
        }) {
            records.record_delivery(id);
        } else if let Some(row) = records.get_mut(&id) {
            row.queued_steer = Some(QueuedSteer::Uncertain);
            row.metadata.held = true;
        }
    }
    true
}

impl RuntimeSessionStore {
    /// Runs before normal claim under the usual session/Turn locks.
    pub(super) fn reconcile_queued_steer(
        &self,
        session_id: uuid::Uuid,
        turns: &mut TurnRecords,
    ) -> Result<()> {
        let unsettled = turns
            .values()
            .filter(|turn| {
                turn.metadata.session_id == session_id
                    && turn.queued_steer == Some(QueuedSteer::Committing)
            })
            .map(|turn| turn.metadata.id)
            .collect::<Vec<_>>();
        if !unsettled.is_empty() {
            let mut updated = turns.clone();
            if reconcile_receipts(&self.core, session_id, &unsettled, &mut updated) {
                persist_turns(&self.turns_path, &updated)?;
                *turns = updated;
            }
        }
        Ok(())
    }
}
