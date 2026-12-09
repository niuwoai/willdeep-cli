//! Dedicated, supervised mobile Runtime. It has no ordinary Daemon client,
//! workspace registration, settings, or general-purpose Harness.

pub(super) mod disk;
mod model;
mod wire;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, ensure};
use tokio::{
    sync::{Mutex, watch},
    task::JoinSet,
};
use uuid::Uuid;
use willdeep_runtime_protocol::TurnStatus;

#[cfg(test)]
pub(super) use wire::snapshot;
pub(super) use wire::snapshot_for;

pub(super) async fn command_for(
    device: &super::DeviceControl,
    runtime: &Runtime,
    id: Uuid,
    selected: &mut Option<Uuid>,
    request: crate::lan_chat::chat::PhoneRequest,
) -> serde_json::Value {
    wire::command(runtime, id, device, selected, request).await
}

const MAX_CONVERSATIONS: usize = 64;
const MAX_RECEIPTS_PER_DEVICE: usize = 512;
const MAX_RECEIPT_DEVICES: usize = 32;
const MAX_STORED_MESSAGES: usize = 80;

pub(super) struct Lease {
    cancelled: watch::Receiver<()>,
    expires: Instant,
}

impl Lease {
    fn active(&self) -> bool {
        Instant::now() < self.expires && self.cancelled.has_changed().is_ok()
    }

    async fn ended(&mut self) {
        tokio::select! {
            _ = self.cancelled.changed() => {},
            _ = tokio::time::sleep_until(self.expires.into()) => {},
        }
    }
}

pub(super) struct Runtime {
    pub(super) home: PathBuf,
    disk: Arc<disk::Disk>,
    state: Arc<Mutex<State>>,
    model: Arc<model::Model>,
    workers: Mutex<JoinSet<()>>,
}

struct State {
    conversations: BTreeMap<Uuid, disk::Conversation>,
    live_tabs: Vec<model::TabSummary>,
    running: HashMap<Uuid, Uuid>,
    last_turn: BTreeMap<Uuid, TurnStatus>,
    receipts: BTreeMap<Uuid, BTreeMap<(Uuid, Uuid), Receipt>>,
    closed: bool,
}

#[derive(Clone, Copy)]
struct Receipt {
    id: Uuid,
    status: TurnStatus,
}

impl Runtime {
    pub(super) async fn open(home: &Path, helper: &Path, provider_source: &Path) -> Result<Self> {
        let disk = Arc::new(disk::Disk::open(home)?);
        let conversations = disk.load()?;
        let model = Arc::new(model::Model::open(helper, &disk.home, provider_source).await?);
        let state = Arc::new(Mutex::new(State {
            conversations,
            live_tabs: Vec::new(),
            running: HashMap::new(),
            last_turn: BTreeMap::new(),
            receipts: BTreeMap::new(),
            closed: false,
        }));
        let mut workers = JoinSet::new();
        let probing_model = Arc::clone(&model);
        let polling_state = Arc::clone(&state);
        workers.spawn(async move {
            probing_model.probe_until_known().await;
            if !probing_model.terminal_tabs_supported() {
                return;
            }
            const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);
            let mut poller = probing_model.tab_poller();
            loop {
                if polling_state.lock().await.closed {
                    return;
                }
                if let Ok(tabs) = poller.poll().await {
                    let mut guard = polling_state.lock().await;
                    if guard.closed {
                        return;
                    }
                    apply_live_tabs(&mut guard, tabs);
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        });
        Ok(Self {
            home: disk.home.clone(),
            disk,
            state,
            model,
            workers: Mutex::new(workers),
        })
    }

    /// Called only after a valid one-time claim. Re-pair or restart never seeds another conversation.
    pub(super) async fn prepare(&self) -> Result<Uuid> {
        let mut state = self.state.lock().await;
        ensure!(!state.closed, "mobile control Runtime stopped");
        if let Some(record) = state
            .conversations
            .values()
            .filter(|record| record.initial)
            .min_by_key(|record| (record.created_at, record.id))
        {
            return Ok(record.id);
        }
        let id = Uuid::new_v4();
        self.create_in(&mut state, id, true)?;
        Ok(id)
    }

    /// Idempotent creation. A crash between the record write and the phone's ack
    /// is answered by the same derived ID on retry; nothing is duplicated.
    fn create_in(&self, state: &mut State, id: Uuid, initial: bool) -> Result<()> {
        ensure!(!state.closed, "mobile control Runtime stopped");
        if state.conversations.contains_key(&id) {
            return Ok(());
        }
        ensure!(
            state.conversations.len() < MAX_CONVERSATIONS,
            "mobile control conversation limit reached"
        );
        let record = disk::Conversation::new(id, initial);
        self.disk.save(&record)?;
        state.conversations.insert(id, record);
        Ok(())
    }

    pub(super) async fn revoke(&self, id: Uuid) {
        self.state.lock().await.receipts.remove(&id);
    }

    pub(super) async fn shutdown(&self) {
        self.state.lock().await.closed = true;
        self.workers.lock().await.shutdown().await;
    }

    /// Whether the paired Mac exposes the terminal tab directory over its
    /// scoped control helper. A Mac whose helper predates it keeps the feature
    /// closed; a probe that merely could not reach the helper is retried later.
    pub(super) fn terminal_tabs_supported(&self) -> bool {
        self.model.terminal_tabs_supported()
    }

    pub(super) fn terminal_control_supported(&self) -> bool {
        self.model.terminal_control_supported()
    }

    /// Terminal tab directory, optionally opening one tab first. Each call owns
    /// a scoped helper child; the derived tab UUID keeps retries idempotent.
    pub(super) async fn terminal_tabs(
        &self,
        create: Option<Uuid>,
    ) -> Result<Vec<model::TabSummary>, &'static str> {
        if self.state.lock().await.closed {
            return Err("mobile_control_stopped");
        }
        let tabs = self.model.terminal_tabs(create).await?;
        let mut guard = self.state.lock().await;
        if !guard.closed {
            apply_live_tabs(&mut guard, tabs.clone());
        }
        Ok(tabs)
    }

    /// Ensures a persisted conversation exists for a live MuseTerm tab (1 tab = 1 session).
    fn ensure_tab_conversation_in(
        &self,
        state: &mut State,
        tab_id: Uuid,
    ) -> Result<bool, &'static str> {
        if state.conversations.contains_key(&tab_id) {
            return Ok(true);
        }
        let Some(tab) = state.live_tabs.iter().find(|tab| tab.id == tab_id).cloned() else {
            return Ok(false);
        };
        if state.conversations.len() >= MAX_CONVERSATIONS {
            return Err("conversation_limit");
        }
        let mut record = disk::Conversation::for_tab(
            tab.id,
            (!tab.title.trim().is_empty()).then_some(tab.title.clone()),
        );
        record.sync_tab_metadata(
            Some(tab.title.as_str()),
            None,
            tab.agent_kind.as_deref(),
            tab.agent_activity.as_deref(),
        );
        self.disk.save(&record).map_err(|_| "message_not_saved")?;
        state.conversations.insert(tab.id, record);
        Ok(true)
    }

    pub(super) async fn local_sessions(&self) -> serde_json::Value {
        let state = self.state.lock().await;
        serde_json::json!({"sessions":state.conversations.values().map(|r| {
            serde_json::json!({"id":r.id,"title":r.title()})
        }).collect::<Vec<_>>()})
    }

    /// Conversation created from the Mac's own management pipe.
    pub(super) async fn create_admin(&self, id: Uuid) -> Result<Uuid, &'static str> {
        let mut state = self.state.lock().await;
        self.create_in(&mut state, id, false)
            .map_err(|_| "create_rejected")?;
        Ok(id)
    }

    async fn submit(
        &self,
        lease: Lease,
        device: Uuid,
        session: Uuid,
        request: Uuid,
        text: String,
        can_control_terminal: bool,
    ) -> Result<Receipt, &'static str> {
        let mut state = self.state.lock().await;
        if state.closed || !lease.active() {
            return Err("send_not_authorized");
        }
        if let Some(receipt) = state
            .receipts
            .get(&device)
            .and_then(|r| r.get(&(session, request)))
        {
            return Ok(*receipt);
        }
        if state.running.contains_key(&session) {
            return Err("session_busy");
        }
        if state.receipts.get(&device).map_or_else(
            || state.receipts.len() >= MAX_RECEIPT_DEVICES,
            |receipts| receipts.len() >= MAX_RECEIPTS_PER_DEVICE,
        ) {
            return Err("request_limit");
        }
        if !state.conversations.contains_key(&session) {
            let _ = self.ensure_tab_conversation_in(&mut state, session)?;
        }
        let mut record = state
            .conversations
            .get(&session)
            .ok_or("unknown_session")?
            .clone();
        let bound_tab_id = record.tab_id.or_else(|| {
            state
                .live_tabs
                .iter()
                .any(|tab| tab.id == session)
                .then_some(session)
        });
        if bound_tab_id.is_some() {
            record.tab_id = bound_tab_id;
        }
        record.push(disk::Role::User, text);
        self.disk.save(&record).map_err(|_| "message_not_saved")?;
        let receipt = Receipt {
            id: Uuid::new_v4(),
            status: TurnStatus::Running,
        };
        state.conversations.insert(session, record.clone());
        state.running.insert(session, receipt.id);
        state
            .receipts
            .entry(device)
            .or_default()
            .insert((session, request), receipt);
        let mut workers = self.workers.lock().await;
        while let Some(result) = workers.try_join_next() {
            if result.is_err() {
                eprintln!("mobile control: a turn worker terminated unexpectedly");
            }
        }
        workers.spawn(finish_turn(
            lease,
            Arc::clone(&self.state),
            Arc::clone(&self.disk),
            Arc::clone(&self.model),
            device,
            session,
            request,
            bound_tab_id,
            can_control_terminal,
            record,
        ));
        Ok(receipt)
    }
}

fn apply_live_tabs(state: &mut State, tabs: Vec<model::TabSummary>) {
    for tab in &tabs {
        if let Some(record) = state.conversations.get_mut(&tab.id) {
            record.sync_tab_metadata(
                Some(tab.title.as_str()),
                None,
                tab.agent_kind.as_deref(),
                tab.agent_activity.as_deref(),
            );
        }
    }
    state.live_tabs = tabs;
}

#[allow(clippy::too_many_arguments)]
async fn finish_turn(
    mut lease: Lease,
    state: Arc<Mutex<State>>,
    disk: Arc<disk::Disk>,
    model: Arc<model::Model>,
    device: Uuid,
    session: Uuid,
    request: Uuid,
    bound_tab_id: Option<Uuid>,
    can_control_terminal: bool,
    mut record: disk::Conversation,
) {
    let mut execution_lease = Lease {
        cancelled: lease.cancelled.clone(),
        expires: lease.expires,
    };
    let result = tokio::select! {
        biased;
        _ = lease.ended() => None,
        result = model.respond(&record, bound_tab_id, can_control_terminal, &mut execution_lease) => Some(result),
    };
    let refreshed_tabs = if model.terminal_tabs_supported() {
        model.terminal_tabs(None).await.ok()
    } else {
        None
    };
    let mut state = state.lock().await;
    if state.closed {
        return;
    }
    if let Some(tabs) = refreshed_tabs {
        apply_live_tabs(&mut state, tabs);
    }
    let status = match result {
        Some(Ok(outcome)) if lease.active() => {
            if let Some(update) = outcome.tab_update {
                record.sync_tab_metadata(
                    update.title.as_deref(),
                    update.directory.as_deref(),
                    update.agent_kind.as_deref(),
                    update.agent_activity.as_deref(),
                );
            }
            record.push(disk::Role::Assistant, outcome.answer);
            if disk.save(&record).is_ok() {
                state.conversations.insert(session, record);
                TurnStatus::Completed
            } else {
                eprintln!("mobile control: could not save the model reply");
                TurnStatus::Failed
            }
        }
        Some(Err(code)) if lease.active() => {
            eprintln!("mobile control turn failed: {code}");
            TurnStatus::Failed
        }
        _ => TurnStatus::Cancelled,
    };
    state.running.remove(&session);
    state.last_turn.insert(session, status);
    if let Some(receipt) = state
        .receipts
        .get_mut(&device)
        .and_then(|receipts| receipts.get_mut(&(session, request)))
    {
        receipt.status = status;
    }
}
