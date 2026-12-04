use super::*;

pub(super) fn list(state: &ServerState, request: &ApiRequest) -> ApiResult {
    let params = params::<willdeep_runtime_protocol::ListTurnsParams>(request)?;
    json_result(state.sessions.queued_messages(params.session_id))
}

pub(super) async fn update(state: &ServerState, request: &ApiRequest) -> ApiResult {
    let params = params::<willdeep_runtime_protocol::UpdateTurnQueueParams>(request)?;
    state
        .sessions
        .update_turn_queue(&params)
        .map_err(|error| ApiFailure::invalid(format!("cannot update queue: {error}")))?;
    state
        .events
        .append(
            "turn.queue_updated",
            format!("session_id={}", params.session_id),
        )
        .map_err(ApiFailure::internal)?;
    // Prioritizing a persistent message is not a request to interrupt the active turn.
    if matches!(
        params.action,
        willdeep_runtime_protocol::QueueAction::SendNow
            | willdeep_runtime_protocol::QueueAction::RunIndependently
    ) {
        state
            .sessions
            .children
            .transaction(|ledger| {
                ledger.operator_input(params.session_id);
                Ok(())
            })
            .map_err(ApiFailure::internal)?;
        state
            .sessions
            .set_yield_suppressed(params.session_id, false)
            .map_err(ApiFailure::internal)?;
    }
    state
        .tasks
        .schedule_session(params.session_id)
        .map_err(ApiFailure::internal)?;
    json_result(state.sessions.queued_messages(params.session_id))
}
