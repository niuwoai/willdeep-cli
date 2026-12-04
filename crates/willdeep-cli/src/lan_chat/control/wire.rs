use super::{Lease, Receipt, Runtime};
use crate::lan_chat::{
    DESKTOP_NAME, DeviceControl, PROTOCOL,
    chat::{self, CREATE, PhoneRequest, ReceiptQuery, SEND},
};
use serde_json::{Value, json};
use uuid::Uuid;
use willdeep_core::session::format_iso8601;

const MAX_HISTORY: usize = 10;
const DISPLAY_TEXT_CHARS: usize = 2_000;

pub(in crate::lan_chat) async fn snapshot(runtime: &Runtime, selected: &mut Option<Uuid>) -> Value {
    let state = runtime.state.lock().await;
    let mut conversations: Vec<_> = state.conversations.values().collect();
    conversations.sort_unstable_by_key(|record| (std::cmp::Reverse(record.updated_at), record.id));
    if selected.is_none_or(|id| !state.conversations.contains_key(&id)) {
        *selected = conversations.first().map(|record| record.id);
    }
    let sessions = conversations.iter().map(|record| json!({
        "id":record.id, "title":record.title(), "is_active":Some(record.id)==*selected,
        "is_responding":state.running.contains_key(&record.id), "updated_at":format_iso8601(record.updated_at)
    })).collect::<Vec<_>>();
    let mut payload = json!({"museterm_lan":true, "museterm_control":true,
        "can_send":!state.closed && selected.is_some(), "can_create":!state.closed && sessions.len() < super::MAX_CONVERSATIONS,
        "desktop_name":DESKTOP_NAME,"protocol_version":PROTOCOL,"sessions":sessions,"messages":[],
        "pending_tools":[],"patch_proposals":[],"queued_messages":[],"workspaces":[],"jobs":[],"worktree_changes":[]});
    if let Some(record) = selected.and_then(|id| state.conversations.get(&id)) {
        let skip = record.messages.len().saturating_sub(MAX_HISTORY);
        payload["active_session_id"] = json!(record.id);
        payload["messages"] = json!(record.messages.iter().enumerate().skip(skip).map(|(index, entry)| json!({
            "id":format!("{}:{}",record.id,record.message_base + index as u64), "role":entry.role,
            "content":chat::clip(&entry.text, DISPLAY_TEXT_CHARS), "session_id":record.id, "is_streaming":false
        })).collect::<Vec<_>>());
        payload["turn_status"] = json!(state.last_turn.get(&record.id));
    }
    payload
}

pub(in crate::lan_chat) async fn command(
    runtime: &Runtime,
    device_id: Uuid,
    device: &DeviceControl,
    selected: &mut Option<Uuid>,
    request: PhoneRequest,
) -> Value {
    match request.kind.as_str() {
        "capabilities.get" => chat::envelope(
            "capabilities.updated",
            request.id,
            None,
            json!({"supports_configuration":false,"museterm_lan":true,"museterm_control":true,"approval_modes":[]}),
        ),
        "session.select" => {
            let Some(session) = request
                .session_id
                .filter(|_| chat::empty_payload(&request.payload))
            else {
                return chat::error(&request, "unknown_session");
            };
            if !runtime
                .state
                .lock()
                .await
                .conversations
                .contains_key(&session)
            {
                return chat::error(&request, "unknown_session");
            }
            *selected = Some(session);
            chat::envelope(
                "ack",
                request.id,
                Some(session),
                json!({"type":"session.select"}),
            )
        }
        CREATE => {
            if request.session_id.is_some() || !chat::empty_payload(&request.payload) {
                return chat::receipt("ack", request.id, request.id, CREATE, "rejected", None);
            }
            let session = chat::derived_session(device_id, request.id);
            let mut state = runtime.state.lock().await;
            if runtime.create_in(&mut state, session, false).is_err() {
                return chat::receipt("ack", request.id, request.id, CREATE, "rejected", None);
            }
            *selected = Some(session);
            chat::receipt(
                "ack",
                request.id,
                request.id,
                CREATE,
                "accepted",
                Some(session),
            )
        }
        SEND => {
            let Some(session) = request.session_id else {
                return chat::error(&request, "unknown_session");
            };
            let Some(text) = chat::send_text(&request.payload) else {
                return chat::error(&request, "invalid_message_text");
            };
            let Some(cancelled) = device.lease.as_ref() else {
                return chat::error(&request, "send_not_authorized");
            };
            let lease = Lease {
                cancelled: cancelled.subscribe(),
                expires: device.expires,
            };
            match runtime
                .submit(lease, device_id, session, request.id, text)
                .await
            {
                Ok(receipt) => send_receipt("ack", request.id, request.id, session, Some(receipt)),
                Err(code) => chat::error(&request, code),
            }
        }
        "request.status" => {
            let Ok(query) = serde_json::from_value::<ReceiptQuery>(request.payload.clone()) else {
                return chat::error(&request, "invalid_receipt_query");
            };
            let state = runtime.state.lock().await;
            match (
                query.operation.as_deref().unwrap_or(SEND),
                request.session_id,
            ) {
                (CREATE, None) => {
                    let session = chat::derived_session(device_id, query.request_id);
                    let found = state
                        .conversations
                        .contains_key(&session)
                        .then_some(session);
                    if found.is_some() {
                        *selected = found;
                    }
                    chat::receipt(
                        "request.status",
                        request.id,
                        query.request_id,
                        CREATE,
                        if found.is_some() {
                            "accepted"
                        } else {
                            "unknown"
                        },
                        found,
                    )
                }
                (SEND, Some(session)) if state.conversations.contains_key(&session) => {
                    let receipt = state
                        .receipts
                        .get(&device_id)
                        .and_then(|items| items.get(&(session, query.request_id)))
                        .copied();
                    send_receipt(
                        "request.status",
                        request.id,
                        query.request_id,
                        session,
                        receipt,
                    )
                }
                _ => chat::error(&request, "invalid_receipt_query"),
            }
        }
        _ => chat::error(&request, "unsupported_command"),
    }
}

fn send_receipt(
    event: &str,
    id: Uuid,
    request: Uuid,
    session: Uuid,
    receipt: Option<Receipt>,
) -> Value {
    let status = if receipt.is_some() {
        "accepted"
    } else {
        "unknown"
    };
    let mut frame = chat::receipt(event, id, request, SEND, status, Some(session));
    if let Some(Receipt { id, status }) = receipt {
        frame["payload"]["turn_id"] = json!(id);
        frame["payload"]["turn_status"] = json!(status);
    }
    frame
}
