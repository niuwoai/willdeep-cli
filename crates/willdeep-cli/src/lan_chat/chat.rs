//! The LAN wire projection. Incoming mobile payloads cannot carry workspace
//! paths, configuration, attachments, approval decisions or Runtime tokens.

use anyhow::{Result, anyhow};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout;
use uuid::Uuid;
use willdeep_core::session::{SessionStore, format_iso8601};
use willdeep_runtime_client::RuntimeClient;
use willdeep_runtime_protocol::{
    ApiResponse, CreateRegisteredSessionParams, RuntimeSession, RuntimeTurn, RuntimeWorkspace,
    SessionStatus, SubmitTurnParams,
};

use super::{
    CREATE_REGISTERED, CreateState, DESKTOP_NAME, Device, Gateway, Grant, IO_DEADLINE, MAX_CREATES,
    MAX_GRANTS, PROTOCOL,
};

const MAX_TEXT: usize = 16_384;
const MAX_HISTORY: usize = 40;
const MAX_DISPLAY_TEXT: usize = 8_000;
const MAX_TITLE: usize = 120;
const MAX_LOCAL_SESSIONS: usize = 100;
const CREATE: &str = "session.create";
const SEND: &str = "message.send";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PhoneRequest {
    pub(super) id: Uuid,
    #[serde(rename = "type")]
    pub(super) kind: String,
    session_id: Option<Uuid>,
    #[serde(default)]
    payload: Value,
    // Existing Android envelope optionally includes a client timestamp.
    #[serde(rename = "ts")]
    _timestamp: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendText {
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptQuery {
    request_id: Uuid,
    operation: Option<String>,
}

pub(super) async fn runtime<T>(
    call: impl Future<Output = Result<ApiResponse<T>, willdeep_runtime_client::ClientError>>,
) -> Result<T> {
    match timeout(IO_DEADLINE, call).await?? {
        ApiResponse::Ok { data, .. } => Ok(data),
        ApiResponse::Error { .. } => Err(anyhow!("Runtime operation did not succeed")),
    }
}

pub(super) fn envelope(kind: &str, id: Uuid, session: Option<Uuid>, payload: Value) -> Value {
    let mut output = json!({"id":id, "type":kind, "payload":payload});
    if let Some(session) = session {
        output["session_id"] = json!(session);
    }
    output
}

fn error(request: &PhoneRequest, code: &str) -> Value {
    envelope(
        "error",
        request.id,
        request.session_id,
        json!({"type":request.kind, "message":code}),
    )
}

fn receipt(
    event: &str,
    id: Uuid,
    request: Uuid,
    operation: &str,
    status: &str,
    session: Option<Uuid>,
) -> Value {
    let mut payload =
        json!({"type":operation,"operation":operation,"request_id":request,"status":status});
    if let Some(session) = session {
        payload["session_id"] = json!(session);
    }
    envelope(event, id, session, payload)
}

fn clip(text: &str, limit: usize) -> String {
    let protected = willdeep_core::judge::redact_credentials_preserving_layout(text);
    let mut chars = protected.chars();
    let mut result: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

fn title(store: &SessionStore, id: Uuid) -> String {
    store
        .load(id)
        .map(|record| clip(record.title.trim(), MAX_TITLE))
        .unwrap_or_default()
}

fn history(store: &SessionStore, id: Uuid) -> Vec<Value> {
    let Ok(record) = store.load(id) else {
        return Vec::new();
    };
    let projected =
        willdeep_core::conversation::project(&record.messages, record.current_plan.as_ref());
    let mut result: Vec<_> = projected.iter().enumerate().rev()
        .filter(|(_, m)| matches!(m.role, "user" | "assistant") && !m.content.trim().is_empty())
        .take(MAX_HISTORY)
        .map(|(index, m)| json!({"id":format!("{id}:{}:{index}", record.compression_generation),
            "role":m.role, "content":clip(&m.content, MAX_DISPLAY_TEXT), "session_id":id, "is_streaming":false}))
        .collect();
    result.reverse();
    result
}

fn session_is_live(s: &RuntimeSession) -> bool {
    s.status != SessionStatus::Archived
}

pub(super) async fn local_workspaces(gateway: &Gateway) -> Result<Value, &'static str> {
    let client = gateway.client().await.map_err(|_| "runtime_unavailable")?;
    let workspaces = runtime(client.workspaces())
        .await
        .map_err(|_| "runtime_unavailable")?;
    Ok(
        json!({"workspaces":workspaces.into_iter().filter(|w| w.root.is_some())
        .map(|w| json!({"id":w.id,"name":w.name})).collect::<Vec<_>>()}),
    )
}

pub(super) async fn local_sessions(gateway: &Gateway) -> Result<Value, &'static str> {
    let client = gateway.client().await.map_err(|_| "runtime_unavailable")?;
    let mut sessions = runtime(client.sessions())
        .await
        .map_err(|_| "runtime_unavailable")?;
    sessions.sort_unstable_by_key(|s| std::cmp::Reverse(s.updated_at));
    let store = SessionStore::new(&gateway.home);
    Ok(
        json!({"sessions":sessions.iter().filter(|s| session_is_live(s)).take(MAX_LOCAL_SESSIONS)
        .map(|s| json!({"id":s.id,"title":title(&store, s.id)})).collect::<Vec<_>>()}),
    )
}

pub(super) async fn check_session(gateway: &Gateway, id: Uuid) -> Result<(), &'static str> {
    let client = gateway.client().await.map_err(|_| "runtime_unavailable")?;
    match runtime(client.session(id)).await {
        Ok(s) if session_is_live(&s) => Ok(()),
        _ => Err("session_unavailable"),
    }
}

async fn registered(client: &RuntimeClient, id: Uuid) -> Result<RuntimeWorkspace> {
    runtime(client.workspaces())
        .await?
        .into_iter()
        .find(|w| w.id == id && w.root.is_some())
        .ok_or_else(|| anyhow!("workspace unavailable"))
}

pub(super) async fn check_workspace(gateway: &Gateway, id: Uuid) -> Result<(), &'static str> {
    let client = gateway.client().await.map_err(|_| "runtime_unavailable")?;
    registered(&client, id)
        .await
        .map(|_| ())
        .map_err(|_| "workspace_unavailable")
}

pub(super) async fn create(
    gateway: &Gateway,
    workspace: Uuid,
    session: Uuid,
    request: Uuid,
) -> Result<Uuid, &'static str> {
    let client = gateway.client().await.map_err(|_| "runtime_unavailable")?;
    let params = CreateRegisteredSessionParams {
        id: session,
        workspace_id: workspace,
    };
    let response: RuntimeSession = runtime(client.call(CREATE_REGISTERED, &params, Some(request)))
        .await
        .map_err(|_| "create_outcome_unknown")?;
    if response.id != session || !session_is_live(&response) {
        return Err("create_outcome_unknown");
    }
    Ok(response.id)
}

pub(super) fn derived_session(device: Uuid, request: Uuid) -> Uuid {
    Uuid::new_v5(
        &device,
        format!("mobile-create-session:{request}").as_bytes(),
    )
}

fn derived_request(device: Uuid, operation: &str, session: Uuid, request: Uuid) -> Uuid {
    Uuid::new_v5(
        &device,
        format!("mobile-lan:{operation}:{session}:{request}").as_bytes(),
    )
}

pub(super) async fn snapshot(
    gateway: &Gateway,
    device: &Device,
    selected: &mut Option<Uuid>,
) -> Value {
    let mut payload = json!({"museterm_lan":true,"can_send":false,"can_create":false,
        "desktop_name":DESKTOP_NAME,"protocol_version":PROTOCOL,"sessions":[],"messages":[],
        "pending_tools":[],"patch_proposals":[],"queued_messages":[],"workspaces":[],"jobs":[],"worktree_changes":[]});
    if device.grants.is_empty() && device.create_workspace.is_none() {
        *selected = None;
        return payload;
    }
    let Ok(client) = gateway.client().await else {
        return payload;
    };
    if let Some(workspace) = device.create_workspace {
        payload["can_create"] = json!(registered(&client, workspace).await.is_ok());
    }
    if device.grants.is_empty() {
        *selected = None;
        return payload;
    }
    let Ok(mut sessions) = runtime(client.sessions()).await else {
        return payload;
    };
    sessions.retain(|s| device.grants.contains_key(&s.id) && session_is_live(s));
    sessions.sort_unstable_by_key(|s| std::cmp::Reverse(s.updated_at));
    if selected.is_none_or(|id| !sessions.iter().any(|s| s.id == id)) {
        *selected = sessions.first().map(|s| s.id);
    }
    let store = SessionStore::new(&gateway.home);
    payload["sessions"] = json!(sessions.iter().map(|s| json!({"id":s.id,"title":title(&store,s.id),
        "is_active":Some(s.id)==*selected, "is_responding":s.active_turn_id.is_some() || s.status==SessionStatus::Queued,
        "updated_at":format_iso8601(s.updated_at)})).collect::<Vec<_>>());
    if let Some(session) = sessions.iter().find(|s| Some(s.id) == *selected) {
        payload["active_session_id"] = json!(session.id);
        payload["can_send"] =
            json!(device.grants[&session.id].can_send() && !session.delegation_read_only);
        payload["messages"] = json!(history(&store, session.id));
        payload["turn_status"] = json!(session.status);
    }
    payload
}

fn empty_payload(payload: &Value) -> bool {
    payload.is_null() || payload.as_object().is_some_and(|map| map.is_empty())
}

pub(super) async fn command(
    gateway: &Gateway,
    device_id: Uuid,
    device: &mut Device,
    selected: &mut Option<Uuid>,
    request: PhoneRequest,
) -> Value {
    match request.kind.as_str() {
        "capabilities.get" => envelope(
            "capabilities.updated",
            request.id,
            None,
            json!({"supports_configuration":false,"museterm_lan":true,"approval_modes":[]}),
        ),
        "session.select" => {
            let Some(session) = request
                .session_id
                .filter(|id| device.grants.contains_key(id))
            else {
                return error(&request, "unknown_session");
            };
            if check_session(gateway, session).await.is_err() {
                return error(&request, "session_unavailable");
            }
            *selected = Some(session);
            envelope(
                "ack",
                request.id,
                Some(session),
                json!({"type":"session.select"}),
            )
        }
        CREATE => {
            if request.session_id.is_some() || !empty_payload(&request.payload) {
                return receipt("ack", request.id, request.id, CREATE, "rejected", None);
            }
            let Some(workspace) = device.create_workspace else {
                return receipt("ack", request.id, request.id, CREATE, "rejected", None);
            };
            let session = derived_session(device_id, request.id);
            match device.creates.get(&request.id) {
                Some(CreateState::Accepted) if device.grants.contains_key(&session) => {
                    *selected = Some(session);
                    return receipt(
                        "ack",
                        request.id,
                        request.id,
                        CREATE,
                        "accepted",
                        Some(session),
                    );
                }
                Some(CreateState::Pending { .. }) => {
                    return receipt("ack", request.id, request.id, CREATE, "unknown", None);
                }
                Some(_) => return receipt("ack", request.id, request.id, CREATE, "rejected", None),
                None => {}
            }
            if device.grants.len() >= MAX_GRANTS
                || device.creates.len() >= MAX_CREATES
                || check_workspace(gateway, workspace).await.is_err()
            {
                return receipt("ack", request.id, request.id, CREATE, "rejected", None);
            }
            device
                .creates
                .insert(request.id, CreateState::Pending { workspace });
            let internal = derived_request(device_id, CREATE, session, request.id);
            if create(gateway, workspace, session, internal).await.is_err() {
                return receipt("ack", request.id, request.id, CREATE, "unknown", None);
            }
            device.creates.insert(request.id, CreateState::Accepted);
            device.grants.insert(session, Grant::default());
            *selected = Some(session);
            receipt(
                "ack",
                request.id,
                request.id,
                CREATE,
                "accepted",
                Some(session),
            )
        }
        SEND => {
            let Some(session) = request
                .session_id
                .filter(|id| device.grants.get(id).is_some_and(|g| g.can_send()))
            else {
                return error(&request, "send_not_authorized");
            };
            let text = serde_json::from_value::<SendText>(request.payload.clone())
                .ok()
                .map(|p| p.text);
            let Some(text) = text.filter(|t| {
                !t.trim().is_empty() && t.chars().count() <= MAX_TEXT && !t.contains('\0')
            }) else {
                return error(&request, "invalid_message_text");
            };
            let Ok(client) = gateway.client().await else {
                return error(&request, "runtime_unavailable");
            };
            let Ok(state) = runtime(client.session(session)).await else {
                return error(&request, "session_unavailable");
            };
            if !session_is_live(&state)
                || state.delegation_read_only
                || !device.grants[&session].can_send()
                || !device.active()
            {
                return error(&request, "send_not_authorized");
            }
            let internal = derived_request(device_id, SEND, session, request.id);
            let params = SubmitTurnParams {
                session_id: session,
                turn_request_id: internal,
                prompt: text,
                attachments: Vec::new(),
                origin_client: None,
                defer_until_released: false,
            };
            let Ok(turn) = runtime(client.submit_turn(&params, internal)).await else {
                return error(&request, "submit_outcome_unknown");
            };
            let mut ack = receipt(
                "ack",
                request.id,
                request.id,
                SEND,
                "accepted",
                Some(session),
            );
            ack["payload"]["turn_id"] = json!(turn.id);
            ack["payload"]["turn_status"] = json!(turn.status);
            ack
        }
        "request.status" => query(gateway, device_id, device, selected, request).await,
        _ => envelope(
            "error",
            request.id,
            None,
            json!({"message":"unsupported_command"}),
        ),
    }
}

async fn find_turn(gateway: &Gateway, session: Uuid, request: Uuid) -> Option<RuntimeTurn> {
    let client = gateway.client().await.ok()?;
    runtime(client.turns(session))
        .await
        .ok()?
        .into_iter()
        .find(|turn| turn.request_id == request)
}

async fn query(
    gateway: &Gateway,
    device_id: Uuid,
    device: &mut Device,
    selected: &mut Option<Uuid>,
    request: PhoneRequest,
) -> Value {
    let Ok(query) = serde_json::from_value::<ReceiptQuery>(request.payload.clone()) else {
        return error(&request, "invalid_receipt_query");
    };
    let original = query.request_id;
    match query.operation.as_deref().unwrap_or(SEND) {
        CREATE if request.session_id.is_none() => {
            let session = derived_session(device_id, original);
            let result = match device.creates.get(&original).copied() {
                Some(CreateState::Accepted) if device.grants.contains_key(&session) => {
                    Some(session)
                }
                Some(CreateState::Pending { workspace })
                    if device.create_workspace == Some(workspace)
                        && device.grants.len() < MAX_GRANTS =>
                {
                    // Only observe an ID that this device attempted earlier, and only
                    // while it still has the originating workspace grant. Never submit again.
                    if check_session(gateway, session).await.is_ok() {
                        device.creates.insert(original, CreateState::Accepted);
                        device.grants.insert(session, Grant::default());
                        Some(session)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if result.is_some() {
                *selected = result;
            }
            receipt(
                "request.status",
                request.id,
                original,
                CREATE,
                if result.is_some() {
                    "accepted"
                } else {
                    "unknown"
                },
                result,
            )
        }
        SEND => {
            let Some(session) = request
                .session_id
                .filter(|id| device.grants.contains_key(id))
            else {
                return error(&request, "unknown_session");
            };
            let internal = derived_request(device_id, SEND, session, original);
            let turn = find_turn(gateway, session, internal).await;
            let mut frame = receipt(
                "request.status",
                request.id,
                original,
                SEND,
                if turn.is_some() {
                    "accepted"
                } else {
                    "unknown"
                },
                Some(session),
            );
            if let Some(turn) = turn {
                frame["payload"]["turn_id"] = json!(turn.id);
                frame["payload"]["turn_status"] = json!(turn.status);
            }
            frame
        }
        _ => error(&request, "invalid_receipt_query"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_identity_is_scoped_to_device_operation_and_session() {
        let (device, session, req) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let first = derived_request(device, SEND, session, req);
        assert_eq!(first, derived_request(device, SEND, session, req));
        assert_ne!(first, derived_request(Uuid::new_v4(), SEND, session, req));
        assert_ne!(first, derived_request(device, CREATE, session, req));
        assert_ne!(first, derived_request(device, SEND, Uuid::new_v4(), req));
        assert_ne!(
            derived_session(device, req),
            derived_session(device, Uuid::new_v4())
        );
    }

    #[test]
    fn mobile_write_shapes_preserve_text_and_refuse_extensions() {
        let body = "  你好\n\n  第二行\n";
        assert_eq!(
            serde_json::from_value::<SendText>(json!({"text":body}))
                .unwrap()
                .text,
            body
        );
        assert!(
            serde_json::from_value::<SendText>(json!({"text":body,"approval_mode":"full_access"}))
                .is_err()
        );
        assert!(empty_payload(&json!({})));
        assert!(!empty_payload(&json!({"workspace_id":Uuid::nil()})));
    }
}
