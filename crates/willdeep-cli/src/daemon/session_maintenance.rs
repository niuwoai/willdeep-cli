//! Model requests create proposals only; the operator owns confirmation.
use super::*;
use child_sessions::Ledger;
use control_api::ApiFailure;
use session_store::{RuntimeSession, RuntimeSessionStatus, RuntimeTurnStatus};
use uuid::Uuid;
use willdeep_runtime_protocol::{ApiRequest, session_maintenance::*};

const MAX_PENDING_PER_SESSION: usize = 8;
pub(super) const COMPRESSION_ORIGIN: &str = "session-maintenance-compress";

pub(super) fn dispatch(
    state: &ServerState,
    request: &ApiRequest,
) -> Result<serde_json::Value, ApiFailure> {
    let proposal_response = state.sessions.children.transaction(|ledger| {
        match request.operation.as_str() {
            PROPOSE => {
                let params: ProposeMaintenanceParams = serde_json::from_value(request.params.clone())?;
                let proposal = propose(state, ledger, request.request_id, params)?;
                Ok(serde_json::json!({
                    "proposal": proposal,
                    "instruction": "The maintenance proposal is recorded, not executed. Tell the user they can review it with /session maintenance after this turn. Do not confirm it yourself."
                }))
            }
            LIST => {
                let params: ListMaintenanceParams = serde_json::from_value(request.params.clone())?;
                let proposals = ledger.maintenance.values().filter(|proposal| {
                    proposal.session_id == params.session_id && matches!(proposal.status, MaintenanceState::Pending | MaintenanceState::Applying)
                }).collect::<Vec<_>>();
                Ok(serde_json::to_value(proposals)?)
            }
            CONFIRM | DISMISS => {
                let params: ActOnMaintenanceParams = serde_json::from_value(request.params.clone())?;
                let proposal = *ledger.maintenance.get(&params.proposal_id)
                    .filter(|proposal| proposal.session_id == params.session_id)
                    .context("Maintenance proposal not found for this Session")?;
                let proposal = if request.operation == CONFIRM {
                    confirm(state, ledger, proposal)?
                } else {
                    let record = ledger.maintenance.get_mut(&proposal.id).unwrap();
                    anyhow::ensure!(matches!(record.status, MaintenanceState::Pending | MaintenanceState::Applying | MaintenanceState::Dismissed), "Completed maintenance cannot be dismissed");
                    record.status = MaintenanceState::Dismissed;
                    *record
                };
                Ok(serde_json::to_value(proposal)?)
            }
            _ => bail!("Unknown session maintenance operation"),
        }
    }).map_err(|error| ApiFailure::invalid(format!("Session maintenance: {error:#}")))?;
    // Schedule only after both the priority decision and acceptance record are
    // visible to readers. Re-confirming never enqueues another Turn.
    if request.operation == CONFIRM {
        let proposal: MaintenanceProposal =
            serde_json::from_value(proposal_response.clone()).map_err(ApiFailure::internal)?;
        if matches!(proposal.status, MaintenanceState::CompressionQueued { .. }) {
            state
                .tasks
                .schedule_session(proposal.session_id)
                .map_err(ApiFailure::internal)?;
        }
    }
    Ok(proposal_response)
}

fn writable_session(state: &ServerState, id: Uuid) -> Result<RuntimeSession> {
    let session = state.sessions.get(id)?.context("Session not found")?;
    let workspace = state
        .workspaces
        .list()?
        .into_iter()
        .find(|workspace| workspace.root == session.workspace)
        .context("Session workspace is no longer registered")?;
    anyhow::ensure!(
        session.parent_session_id.is_none()
            && !session.delegation_read_only
            && workspace
                .access
                .with_session_override(session.approval_mode)
                != WorkspaceAccess::ReadOnly,
        "Only a writable main Session can request maintenance"
    );
    anyhow::ensure!(
        session.status != RuntimeSessionStatus::Archived,
        "Session is already archived"
    );
    Ok(session)
}

fn propose(
    state: &ServerState,
    ledger: &mut Ledger,
    id: Uuid,
    params: ProposeMaintenanceParams,
) -> Result<MaintenanceProposal> {
    let proposal = MaintenanceProposal {
        id,
        session_id: params.session_id,
        source_turn_id: params.source_turn_id,
        action: params.action,
        status: MaintenanceState::Pending,
    };
    if let Some(existing) = ledger.maintenance.get(&id) {
        anyhow::ensure!(
            existing.session_id == proposal.session_id
                && existing.source_turn_id == proposal.source_turn_id
                && existing.action == proposal.action,
            "Maintenance proposal ID already has different parameters"
        );
        return Ok(*existing);
    }
    let session = writable_session(state, params.session_id)?;
    anyhow::ensure!(
        session.active_turn_id == Some(params.source_turn_id),
        "Maintenance requires the current active Turn"
    );
    let source = state
        .sessions
        .get_turn(params.source_turn_id)?
        .context("Maintenance source Turn not found")?;
    let origin = state.sessions.turn_origin(source.id)?;
    anyhow::ensure!(
        source.session_id == session.id
            && source.status == RuntimeTurnStatus::Running
            && willdeep_core::usage_ledger::ClientKind::parse_origin(origin.as_deref()).0
                == willdeep_core::usage_ledger::ClientKind::Tui,
        "Maintenance proposals require a running TUI Turn"
    );
    anyhow::ensure!(
        ledger
            .maintenance
            .values()
            .filter(|proposal| proposal.session_id == session.id
                && proposal.status == MaintenanceState::Pending)
            .count()
            < MAX_PENDING_PER_SESSION,
        "Too many pending maintenance proposals; review them first"
    );
    ledger.maintenance.insert(id, proposal);
    Ok(proposal)
}

fn confirm(
    state: &ServerState,
    ledger: &mut Ledger,
    proposal: MaintenanceProposal,
) -> Result<MaintenanceProposal> {
    match proposal.status {
        MaintenanceState::CompressionQueued { .. } | MaintenanceState::Archived => {
            return Ok(proposal);
        }
        MaintenanceState::Applying => bail!(
            "A previous confirmation did not return a receipt; inspect the Session before making a new proposal"
        ),
        MaintenanceState::Dismissed => bail!("Maintenance proposal was dismissed"),
        MaintenanceState::Pending => {}
    }
    let session = writable_session(state, proposal.session_id)?;
    let _ownership = state
        .sessions
        .claim_maintenance(session.id, proposal.source_turn_id)?;
    ledger.maintenance.get_mut(&proposal.id).unwrap().status = MaintenanceState::Applying;
    state.sessions.children.persist(ledger)?;
    let status = match proposal.action {
        MaintenanceAction::Compress => {
            let (turn, _, _) = state.sessions.enqueue_turn_under_control(
                session.id,
                session_store::CreateRuntimeTurn {
                    team_control: None,
                    request_id: child_sessions::stable_id(&[
                        "session-maintenance-compress",
                        &proposal.id.to_string(),
                    ]),
                    prompt: "/compress".into(),
                    attachments: Vec::new(),
                    origin_client: Some(COMPRESSION_ORIGIN.into()),
                    defer_until_released: false,
                },
                ledger,
            )?;
            MaintenanceState::CompressionQueued { turn_id: turn.id }
        }
        MaintenanceAction::Archive => {
            state.sessions.archive_under_control(session.id)?;
            // Publish the same state change as manual archive for connected clients.
            // The durable archive remains successful if publishing the event fails.
            if let Err(error) = state
                .events
                .append("session.archived", format!("session_id={}", session.id))
            {
                eprintln!(
                    "warning: maintenance_archive_event_failed session_id={} error={error:#}",
                    session.id
                );
            }
            MaintenanceState::Archived
        }
    };
    let record = ledger.maintenance.get_mut(&proposal.id).unwrap();
    record.status = status;
    Ok(*record)
}

#[cfg(test)]
mod tests;
