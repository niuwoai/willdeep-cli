use super::*;

pub(super) fn list(state: &ServerState, request: &ApiRequest) -> ApiResult {
    let params = params::<willdeep_runtime_protocol::ListTurnsParams>(request)?;
    json_result(state.sessions.queued_messages(params.session_id))
}

pub(super) fn update(state: &ServerState, request: &ApiRequest) -> ApiResult {
    let params = params::<willdeep_runtime_protocol::UpdateTurnQueueParams>(request)?;
    let pending = state.sessions.update_turn_queue(&params).map_err(|error| {
        if error.is::<session_store::queue_steer::QueuedInputCommitting>() {
            ApiFailure::conflict(error.to_string())
        } else {
            ApiFailure::invalid(format!("cannot update queue: {error}"))
        }
    })?;
    let session_id = params.session_id;
    // The response acknowledges the persisted mutation. Attempt every follow-up
    // even if one of the other services is temporarily unavailable.
    if let Err(error) = state
        .events
        .append("turn.queue_updated", format!("session_id={session_id}"))
    {
        eprintln!("notify queue update for Session {session_id}: {error:#}");
    }
    if matches!(
        params.action,
        willdeep_runtime_protocol::QueueAction::SendNow
            | willdeep_runtime_protocol::QueueAction::RunIndependently
    ) {
        if let Err(error) = state.sessions.children.transaction(|ledger| {
            ledger.operator_input(session_id);
            Ok(())
        }) {
            eprintln!("record priority queue input for Session {session_id}: {error:#}");
        }
        if let Err(error) = state.sessions.set_yield_suppressed(session_id, false) {
            eprintln!("release queue yield suppression for Session {session_id}: {error:#}");
        }
    }
    if let Err(error) = state.tasks.schedule_session(session_id) {
        eprintln!("schedule queue update for Session {session_id}: {error:#}");
    }
    json(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::tests::{test_runtime_session_store, test_server_state_with_scheduler};
    use serde_json::json;

    #[tokio::test]
    async fn queue_update_acknowledges_commit_even_if_event_cannot_be_written() {
        let root =
            std::env::temp_dir().join(format!("runtime-queue-event-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let sessions = test_runtime_session_store(&root);
        let session = sessions
            .create(session_store::CreateRuntimeSession {
                id: None,
                workspace: root.clone(),
                profile: None,
                model: None,
                config: None,
                title: Some("Queue event fixture".to_owned()),
            })
            .unwrap();
        let (turn, _) = sessions
            .enqueue_turn(
                session.id,
                session_store::CreateRuntimeTurn {
                    team_control: None,
                    request_id: uuid::Uuid::new_v4(),
                    prompt: "Held for release".to_owned(),
                    attachments: Vec::new(),
                    origin_client: None,
                    defer_until_released: true,
                },
            )
            .unwrap();
        let (scheduler, mut scheduled) = tokio::sync::mpsc::unbounded_channel();
        let mut state = test_server_state_with_scheduler(&root, sessions, scheduler);
        let cache = root.join("request-cache.json");
        state.idempotency = Arc::new(IdempotencyStore::open(cache.clone()).unwrap());
        let request = ApiRequest::new(
            "turn.queue.update",
            json!({
                "session_id": session.id, "action": "send_now", "message_id": turn.id,
            }),
        );
        let mut events = state.events.subscribe();
        let event_cursor = state.events.latest_sequence();

        let turns_path = root.join("turns.json");
        let backup = root.join("turns.backup.json");
        std::fs::rename(&turns_path, &backup).unwrap();
        std::fs::create_dir(&turns_path).unwrap();
        let rejected = dispatch_idempotent(&state, request.clone()).await;
        assert_eq!(rejected.status, StatusCode::BAD_REQUEST);
        assert!(state.sessions.queued_messages(session.id).unwrap()[0].held);
        assert!(scheduled.try_recv().is_err());
        assert!(events.try_recv().is_err());
        std::fs::remove_dir(&turns_path).unwrap();
        std::fs::rename(backup, turns_path).unwrap();

        let events_path = root.join("events.ndjson");
        if events_path.exists() {
            std::fs::rename(&events_path, root.join("events.backup.ndjson")).unwrap();
        }
        std::fs::create_dir(&events_path).unwrap();
        let retry = ApiRequest::new(&request.operation, request.params);
        let accepted = dispatch_idempotent(&state, retry.clone()).await;
        assert_eq!(accepted.status, StatusCode::OK);
        let pending = accepted.body.clone().into_result().unwrap();
        assert_eq!(pending[0]["held"], false);
        assert_eq!(scheduled.try_recv().unwrap(), session.id);
        assert_eq!(state.events.latest_sequence(), event_cursor);
        assert!(events.try_recv().is_err());

        state.idempotency = Arc::new(IdempotencyStore::open(cache).unwrap());
        let replay = dispatch_idempotent(&state, retry).await;
        assert_eq!(replay.status, accepted.status);
        assert_eq!(replay.body.into_result().unwrap(), pending);
        assert!(scheduled.try_recv().is_err());

        let submission = ApiRequest::new(
            "turn.submit",
            json!({
                "session_id": session.id, "turn_request_id": uuid::Uuid::new_v4(),
                "prompt": "Another queued message", "defer_until_released": true,
            }),
        );
        let accepted = dispatch_idempotent(&state, submission.clone()).await;
        assert_eq!(accepted.status, StatusCode::OK);
        let submitted = accepted.body.into_result().unwrap();
        assert_eq!(scheduled.try_recv().unwrap(), session.id);
        let replay = dispatch_idempotent(&state, submission).await;
        assert_eq!(replay.body.into_result().unwrap(), submitted);
        assert!(scheduled.try_recv().is_err());
        assert_eq!(state.events.latest_sequence(), event_cursor);
        assert!(events.try_recv().is_err());

        let reopened =
            session_store::RuntimeSessionStore::open(root.join("runtime-sessions.json"), &root)
                .unwrap();
        let pending = reopened.queued_messages(session.id).unwrap();
        assert!(!pending[0].held);
        assert!(pending[1].held);
        assert_eq!(json!(pending[1].id), submitted["id"]);
        drop(reopened);
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }
}
