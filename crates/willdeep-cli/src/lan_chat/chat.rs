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
    ApiResponse, CreateRegisteredSessionParams, ErrorCode, RuntimeSession, RuntimeTurn,
    RuntimeWorkspace, SessionStatus, SubmitTurnParams,
};

use super::{
    CREATE_REGISTERED, CreateState, DESKTOP_NAME, Device, DeviceView, Gateway, IO_DEADLINE,
    MAX_GRANTS, PROTOCOL,
};

const MAX_TEXT: usize = 16_384;
const MAX_HISTORY: usize = 40;
const MAX_DISPLAY_TEXT: usize = 8_000;
const MAX_TITLE: usize = 120;
const MAX_LOCAL_SESSIONS: usize = 100;
pub(super) const CREATE: &str = "session.create";
pub(super) const SEND: &str = "message.send";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PhoneRequest {
    pub(super) id: Uuid,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) session_id: Option<Uuid>,
    #[serde(default)]
    pub(super) payload: Value,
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
pub(super) struct ReceiptQuery {
    pub(super) request_id: Uuid,
    pub(super) operation: Option<String>,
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

pub(super) fn error(request: &PhoneRequest, code: &str) -> Value {
    envelope(
        "error",
        request.id,
        request.session_id,
        json!({"type":request.kind, "message":code}),
    )
}

pub(super) fn receipt(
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

pub(super) fn clip(text: &str, limit: usize) -> String {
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
    match issue_create(&client, workspace, session, request).await {
        CreateOutcome::Accepted => Ok(session),
        CreateOutcome::Rejected => Err("create_rejected"),
        CreateOutcome::Unknown => Err("create_outcome_unknown"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CreateOutcome {
    Accepted,
    Rejected,
    Unknown,
}

impl CreateOutcome {
    fn status(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
        }
    }
}

fn create_outcome(response: ApiResponse<RuntimeSession>, session: Uuid) -> CreateOutcome {
    match response {
        ApiResponse::Ok { data, .. } if data.id == session && session_is_live(&data) => {
            CreateOutcome::Accepted
        }
        ApiResponse::Error { error, .. }
            if matches!(
                error.code,
                ErrorCode::NotFound
                    | ErrorCode::Unauthorized
                    | ErrorCode::Forbidden
                    | ErrorCode::UnsupportedOperation
                    | ErrorCode::UnsupportedProtocol
            ) || (error.code == ErrorCode::Unavailable && error.retryable) =>
        {
            // These responses are issued before creating a session (including
            // the retryable Unavailable from the daemon's drain gate).
            CreateOutcome::Rejected
        }
        // For example, writing the session-created event can fail after the
        // session already exists. Always reconcile ambiguous outcomes by ID.
        _ => CreateOutcome::Unknown,
    }
}

async fn issue_create(
    client: &RuntimeClient,
    workspace: Uuid,
    session: Uuid,
    request: Uuid,
) -> CreateOutcome {
    let params = CreateRegisteredSessionParams {
        id: session,
        workspace_id: workspace,
    };
    match timeout(
        IO_DEADLINE,
        client.call(CREATE_REGISTERED, &params, Some(request)),
    )
    .await
    {
        Ok(Ok(response)) => create_outcome(response, session),
        _ => CreateOutcome::Unknown,
    }
}

pub(super) fn derived_terminal_tab(device: Uuid, request: Uuid) -> Uuid {
    Uuid::new_v5(&device, format!("mobile-terminal-tab:{request}").as_bytes())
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
    device: DeviceView,
    selected: &mut Option<Uuid>,
) -> Value {
    if selected.is_some_and(|id| !device.grants.contains_key(&id)) {
        *selected = None;
    }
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
    let home = gateway.home.clone();
    let active = *selected;
    let mut with_sessions = payload.clone();
    // Cancellation detaches a running blocking task. Keep its slot until the
    // actual disk work finishes so repeated revocations cannot pile up reads.
    let Ok(permit) = gateway.snapshot_projections.clone().acquire_owned().await else {
        return payload;
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let store = SessionStore::new(&home);
        with_sessions["sessions"] = json!(sessions.iter().map(|s| json!({"id":s.id,"title":title(&store,s.id),
            "is_active":Some(s.id)==active, "is_responding":s.active_turn_id.is_some() || s.status==SessionStatus::Queued,
            "updated_at":format_iso8601(s.updated_at)})).collect::<Vec<_>>());
        if let Some(session) = sessions.iter().find(|s| Some(s.id) == active) {
            with_sessions["active_session_id"] = json!(session.id);
            with_sessions["can_send"] =
                json!(device.grants[&session.id].can_send() && !session.delegation_read_only);
            with_sessions["messages"] = json!(history(&store, session.id));
            with_sessions["turn_status"] = json!(session.status);
        }
        with_sessions
    }).await {
        Ok(view) => view,
        Err(error) => {
            eprintln!("mobile LAN snapshot projection failed: {error}");
            payload
        }
    }
}

pub(super) fn empty_payload(payload: &Value) -> bool {
    payload.is_null() || payload.as_object().is_some_and(|map| map.is_empty())
}

fn prior_create(device: &Device, request: Uuid, session: Uuid) -> Option<CreateOutcome> {
    match device.creates.get(&request) {
        Some(CreateState::Accepted) if device.grants.contains_key(&session) => {
            Some(CreateOutcome::Accepted)
        }
        Some(CreateState::Pending { .. }) => Some(CreateOutcome::Unknown),
        Some(CreateState::Accepted) => Some(CreateOutcome::Rejected),
        None => device
            .retired_creates
            .contains(&request)
            .then_some(CreateOutcome::Rejected),
    }
}

fn complete_create(
    device: &mut Device,
    request: Uuid,
    session: Uuid,
    outcome: CreateOutcome,
) -> CreateOutcome {
    if !matches!(
        prior_create(device, request, session),
        Some(CreateOutcome::Unknown)
    ) {
        return prior_create(device, request, session).unwrap_or(CreateOutcome::Rejected);
    }
    match outcome {
        CreateOutcome::Rejected => {
            device.creates.remove(&request);
            device.retired_creates.insert(request);
            CreateOutcome::Rejected
        }
        CreateOutcome::Accepted if device.grants.len() < MAX_GRANTS => {
            device.creates.insert(request, CreateState::Accepted);
            device.grants.entry(session).or_default();
            CreateOutcome::Accepted
        }
        _ => CreateOutcome::Unknown,
    }
}

fn create_receipt(
    event: &str,
    id: Uuid,
    original: Uuid,
    outcome: CreateOutcome,
    session: Uuid,
    selected: &mut Option<Uuid>,
) -> Value {
    let accepted = (outcome == CreateOutcome::Accepted).then_some(session);
    if accepted.is_some() {
        *selected = accepted;
    }
    receipt(event, id, original, CREATE, outcome.status(), accepted)
}

fn remember_create(device: &mut Device, session: Uuid, outcome: CreateOutcome) -> CreateOutcome {
    if outcome == CreateOutcome::Accepted {
        device.last_selected = Some(session);
    }
    outcome
}

async fn create_from_phone(
    gateway: &Gateway,
    device_id: Uuid,
    revision: u64,
    request: Uuid,
    session: Uuid,
) -> CreateOutcome {
    let workspace = gateway
        .authorized(device_id, revision, |d| {
            let workspace = d.create_workspace.ok_or(CreateOutcome::Rejected)?;
            if let Some(outcome) = prior_create(d, request, session) {
                return Err(remember_create(d, session, outcome));
            }
            d.can_start_create()
                .then_some(workspace)
                .ok_or(CreateOutcome::Rejected)
        })
        .await
        .unwrap_or(Err(CreateOutcome::Rejected));
    let workspace = match workspace {
        Ok(workspace) => workspace,
        Err(outcome) => return outcome,
    };
    let Ok(client) = gateway.client().await else {
        return CreateOutcome::Rejected;
    };
    // Recheck the lease and authorization epoch *after* waiting for Runtime.
    // Inserting Pending is the admission point; later revocation cannot undo
    // an admitted Runtime write, but it can stop the result from being shared.
    let admitted = gateway
        .authorized(device_id, revision, |d| {
            if let Some(outcome) = prior_create(d, request, session) {
                return Err(remember_create(d, session, outcome));
            }
            if d.create_workspace != Some(workspace) || !d.can_start_create() {
                return Err(CreateOutcome::Rejected);
            }
            d.creates
                .insert(request, CreateState::Pending { workspace });
            Ok(())
        })
        .await
        .unwrap_or(Err(CreateOutcome::Rejected));
    if let Err(outcome) = admitted {
        return outcome;
    }
    let internal = derived_request(device_id, CREATE, session, request);
    let outcome = issue_create(&client, workspace, session, internal).await;
    gateway
        .with_device(device_id, |d| {
            let outcome = complete_create(d, request, session, outcome);
            remember_create(d, session, outcome)
        })
        .await
        .unwrap_or(CreateOutcome::Rejected)
}

pub(super) fn send_text(payload: &Value) -> Option<String> {
    serde_json::from_value::<SendText>(payload.clone())
        .ok()
        .map(|p| p.text)
        .filter(|t| !t.trim().is_empty() && t.chars().count() <= MAX_TEXT && !t.contains('\0'))
}

pub(super) async fn command(
    gateway: &Gateway,
    device_id: Uuid,
    revision: u64,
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
            let Some(session) = request.session_id else {
                return error(&request, "unknown_session");
            };
            if gateway
                .authorized(device_id, revision, |d| d.grants.contains_key(&session))
                .await
                != Some(true)
            {
                return error(&request, "unknown_session");
            }
            if check_session(gateway, session).await.is_err() {
                return error(&request, "session_unavailable");
            }
            if gateway
                .authorized(device_id, revision, |d| {
                    d.last_selected = Some(session);
                })
                .await
                .is_none()
            {
                return error(&request, "unknown_session");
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
            let session = derived_session(device_id, request.id);
            let outcome =
                create_from_phone(gateway, device_id, revision, request.id, session).await;
            create_receipt("ack", request.id, request.id, outcome, session, selected)
        }
        SEND => {
            let Some(session) = request.session_id else {
                return error(&request, "send_not_authorized");
            };
            let can_send = |d: &mut Device| d.grants.get(&session).is_some_and(|g| g.can_send());
            if gateway.authorized(device_id, revision, can_send).await != Some(true) {
                return error(&request, "send_not_authorized");
            }
            let Some(text) = send_text(&request.payload) else {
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
                || gateway.authorized(device_id, revision, can_send).await != Some(true)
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
        "request.status" => query(gateway, device_id, revision, selected, request).await,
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
    revision: u64,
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
            let view = gateway.authorized(device_id, revision, |d| {
                if matches!(d.creates.get(&original), Some(CreateState::Pending { workspace }) if d.create_workspace == Some(*workspace)) {
                    None
                } else {
                    let outcome = prior_create(d, original, session).unwrap_or(CreateOutcome::Unknown);
                    Some(remember_create(d, session, outcome))
                }
            }).await.unwrap_or(Some(CreateOutcome::Rejected));
            // A pending request may only be reconciled by observing its existing
            // session. No replay, and the originating grant must still be valid.
            let outcome = match view {
                Some(outcome) => outcome,
                None if check_session(gateway, session).await.is_ok() => gateway
                    .authorized(device_id, revision, |d| {
                        let outcome =
                            complete_create(d, original, session, CreateOutcome::Accepted);
                        remember_create(d, session, outcome)
                    })
                    .await
                    .unwrap_or(CreateOutcome::Rejected),
                None => CreateOutcome::Unknown,
            };
            create_receipt(
                "request.status",
                request.id,
                original,
                outcome,
                session,
                selected,
            )
        }
        SEND => {
            let Some(session) = request.session_id else {
                return error(&request, "unknown_session");
            };
            if gateway
                .authorized(device_id, revision, |d| d.grants.contains_key(&session))
                .await
                != Some(true)
            {
                return error(&request, "unknown_session");
            }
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
    use std::time::{Duration, Instant};

    #[test]
    fn create_classifies_only_confirmed_rejections_as_terminal() {
        let session = Uuid::new_v4();
        for (code, retryable, expected) in [
            (ErrorCode::NotFound, false, CreateOutcome::Rejected),
            (ErrorCode::Unavailable, true, CreateOutcome::Rejected),
            (ErrorCode::Unavailable, false, CreateOutcome::Unknown),
            (ErrorCode::InvalidRequest, false, CreateOutcome::Unknown),
            (ErrorCode::Internal, false, CreateOutcome::Unknown),
        ] {
            let response = ApiResponse::error(code, "test error", retryable, "test", None);
            assert_eq!(create_outcome(response, session), expected, "{code:?}");
        }
    }

    #[test]
    fn retired_requests_release_live_slots_without_allowing_replay() {
        let mut device = Device::new(
            String::new(),
            [0; 32],
            Instant::now() + Duration::from_secs(60),
        );
        let (device_id, workspace) = (Uuid::new_v4(), Uuid::new_v4());
        let requests: Vec<_> = (0..super::super::MAX_CREATES)
            .map(|_| Uuid::new_v4())
            .collect();
        for request in &requests {
            device
                .creates
                .insert(*request, CreateState::Pending { workspace });
        }
        assert!(!device.can_start_create());
        let retired = requests[0];
        let session = derived_session(device_id, retired);
        assert_eq!(
            complete_create(&mut device, retired, session, CreateOutcome::Rejected),
            CreateOutcome::Rejected
        );
        assert!(device.can_start_create());
        assert_eq!(
            prior_create(&device, retired, session),
            Some(CreateOutcome::Rejected)
        );
        assert_eq!(
            complete_create(&mut device, retired, session, CreateOutcome::Accepted),
            CreateOutcome::Rejected
        );
        assert!(!device.grants.contains_key(&session));
        device.set_create_workspace(Some(workspace));
        device.set_create_workspace(None);
        device.set_create_workspace(Some(workspace));
        let pending = requests[1];
        assert_eq!(
            prior_create(&device, pending, derived_session(device_id, pending)),
            Some(CreateOutcome::Rejected)
        );
        assert!(device.creates.is_empty());
        while device.retired_creates.len() < super::super::MAX_CREATE_HISTORY {
            device.retired_creates.insert(Uuid::new_v4());
        }
        assert!(!device.can_start_create());
    }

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
