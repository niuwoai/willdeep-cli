//! A model may suggest maintenance; only an operator may confirm it.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PROPOSE: &str = "session.maintenance.propose";
pub const LIST: &str = "session.maintenance.list";
pub const CONFIRM: &str = "session.maintenance.confirm";
pub const DISMISS: &str = "session.maintenance.dismiss";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceAction {
    Compress,
    Archive,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MaintenanceState {
    Pending,
    /// Persisted before the effect; never automatically retried after a crash.
    Applying,
    CompressionQueued {
        turn_id: Uuid,
    },
    Archived,
    Dismissed,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaintenanceProposal {
    pub id: Uuid,
    pub session_id: Uuid,
    pub source_turn_id: Uuid,
    pub action: MaintenanceAction,
    pub status: MaintenanceState,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposeMaintenanceParams {
    pub session_id: Uuid,
    pub source_turn_id: Uuid,
    pub action: MaintenanceAction,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListMaintenanceParams {
    pub session_id: Uuid,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActOnMaintenanceParams {
    pub session_id: Uuid,
    pub proposal_id: Uuid,
}
