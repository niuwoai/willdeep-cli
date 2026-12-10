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

const TABS_LIST: &str = "museterm.tabs.list";
const TABS_CREATE: &str = "museterm.tabs.create";
const TABS_UPDATED: &str = "museterm.tabs.updated";

#[cfg(test)]
pub(in crate::lan_chat) async fn snapshot(runtime: &Runtime, selected: &mut Option<Uuid>) -> Value {
    snapshot_for(runtime, true, false, selected).await
}

pub(in crate::lan_chat) async fn snapshot_for(
    runtime: &Runtime,
    can_create_terminal_tab: bool,
    can_control_terminal: bool,
    selected: &mut Option<Uuid>,
) -> Value {
    let state = runtime.state.lock().await;
    let tabs_supported = runtime.terminal_tabs_supported();
    let project_tabs = tabs_supported && !state.live_tabs.is_empty();
    let sessions: Vec<Value> = if project_tabs {
        if selected.is_none_or(|id| {
            !state.live_tabs.iter().any(|tab| tab.id == id)
                && !state.conversations.contains_key(&id)
        }) {
            *selected = state
                .live_tabs
                .iter()
                .find(|tab| tab.is_selected)
                .or_else(|| state.live_tabs.first())
                .map(|tab| tab.id);
        }
        state
            .live_tabs
            .iter()
            .map(|tab| {
                let record = state.conversations.get(&tab.id);
                let title = if !tab.title.trim().is_empty() {
                    tab.title.clone()
                } else {
                    record
                        .map(|r| r.title())
                        .filter(|t| !t.trim().is_empty())
                        .unwrap_or_default()
                };
                let updated_at = record.map(|r| r.updated_at).unwrap_or(0);
                let mut item = json!({
                    "id": tab.id,
                    "title": title,
                    "is_active": Some(tab.id) == *selected,
                    "is_responding": state.running.contains_key(&tab.id),
                    "updated_at": format_iso8601(updated_at),
                    "is_terminal_tab": true,
                    "tab_state": tab.state,
                });
                if let Some(kind) = &tab.agent_kind {
                    item["agent_kind"] = json!(kind);
                }
                if let Some(activity) = &tab.agent_activity {
                    item["agent_activity"] = json!(activity);
                }
                item
            })
            .collect()
    } else {
        let mut conversations: Vec<_> = state.conversations.values().collect();
        conversations
            .sort_unstable_by_key(|record| (std::cmp::Reverse(record.updated_at), record.id));
        if selected.is_none_or(|id| !state.conversations.contains_key(&id)) {
            *selected = conversations.first().map(|record| record.id);
        }
        conversations
            .iter()
            .map(|record| {
                json!({
                    "id": record.id,
                    "title": record.title(),
                    "is_active": Some(record.id) == *selected,
                    "is_responding": state.running.contains_key(&record.id),
                    "updated_at": format_iso8601(record.updated_at)
                })
            })
            .collect()
    };
    let can_create = if tabs_supported {
        !state.closed && can_create_terminal_tab && sessions.len() < super::MAX_CONVERSATIONS
    } else {
        !state.closed && sessions.len() < super::MAX_CONVERSATIONS
    };
    let mut payload = json!({
        "museterm_lan":true, "museterm_control":true,
        "can_send":!state.closed && selected.is_some(), "can_create":can_create,
        "desktop_name":DESKTOP_NAME,"protocol_version":PROTOCOL,"sessions":sessions,"messages":[],
        "pending_tools":[],"patch_proposals":[],"queued_messages":[],"workspaces":[],"jobs":[],"worktree_changes":[]});
    // Never make the first authenticated snapshot wait on a capability probe: a
    // slow Mac would stall the phone's very first frame. Report what is already
    // known and let the probe's result land on a later snapshot.
    payload["museterm_terminal_tabs"] = json!(tabs_supported);
    payload["museterm_terminal_control"] =
        json!(can_control_terminal && runtime.terminal_control_supported());
    if let Some(active_id) = *selected {
        payload["active_session_id"] = json!(active_id);
        payload["turn_status"] = json!(state.last_turn.get(&active_id));
        if let Some(record) = state.conversations.get(&active_id) {
            let skip = record.messages.len().saturating_sub(MAX_HISTORY);
            let mut rendered: Vec<Value> = record
                .messages
                .iter()
                .enumerate()
                .skip(skip)
                .map(|(index, entry)| {
                    json!({
                        "id": format!("{}:{}", record.id, record.message_base + index as u64),
                        "role": entry.role,
                        "content": chat::clip(&entry.text, DISPLAY_TEXT_CHARS),
                        "session_id": record.id,
                        "is_streaming": false
                    })
                })
                .collect();
            if let Some(turn_id) = state.running.get(&active_id)
                && let Some(progress) = state.progress.get(&active_id)
            {
                rendered.push(json!({
                    "id": format!("{}:progress:{}", record.id, turn_id),
                    "role": "assistant",
                    "content": progress,
                    "session_id": record.id,
                    "is_streaming": true
                }));
            }
            payload["messages"] = json!(rendered);
        }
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
            let mut state = runtime.state.lock().await;
            let exists = if state.conversations.contains_key(&session) {
                true
            } else {
                runtime
                    .ensure_tab_conversation_in(&mut state, session)
                    .unwrap_or(false)
            };
            if !exists {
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
            if runtime.terminal_tabs_supported() {
                if !device.terminal_create {
                    return chat::receipt("ack", request.id, request.id, CREATE, "rejected", None);
                }
                let execute_create = (!device.tab_create_replayed).then_some(session);
                match runtime.terminal_tabs(execute_create).await {
                    Ok(tabs) if tabs.iter().any(|tab| tab.id == session) => {
                        let mut state = runtime.state.lock().await;
                        if runtime
                            .ensure_tab_conversation_in(&mut state, session)
                            .is_err()
                        {
                            return chat::receipt(
                                "ack", request.id, request.id, CREATE, "rejected", None,
                            );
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
                    _ => chat::receipt("ack", request.id, request.id, CREATE, "rejected", None),
                }
            } else {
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
                .submit(
                    lease,
                    device_id,
                    session,
                    request.id,
                    text,
                    device.terminal_control,
                )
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
        TABS_LIST | TABS_CREATE => {
            if request.session_id.is_some() || !chat::empty_payload(&request.payload) {
                return chat::error(&request, "invalid_tab_command");
            }
            if !runtime.terminal_tabs_supported() {
                return chat::error(&request, "terminal_tabs_unsupported");
            }
            // The directory is readable by any authenticated control device;
            // only an explicit per-device grant may open a terminal.
            if request.kind == TABS_CREATE && !device.terminal_create {
                return chat::error(&request, "terminal_create_not_authorized");
            }
            let create = (request.kind == TABS_CREATE)
                .then(|| chat::derived_terminal_tab(device_id, request.id));
            let execute_create = create.filter(|_| !device.tab_create_replayed);
            match runtime.terminal_tabs(execute_create).await {
                Ok(tabs) if create.is_some_and(|id| !tabs.iter().any(|tab| tab.id == id)) => {
                    chat::error(&request, "terminal_create_outcome_unknown")
                }
                Ok(tabs) => chat::envelope(
                    TABS_UPDATED,
                    request.id,
                    None,
                    json!({"command_id":request.id,"tabs":tabs,
                        "can_create":device.terminal_create,
                        "created_tab_id":create}),
                ),
                Err(code) => chat::error(&request, code),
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
