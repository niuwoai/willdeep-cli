//! MuseTerm's scoped TLS gateway. Runtime remains the only chat executor;
//! the parent pipe grants authority and the network API offers only typed chat operations.

mod access;
mod chat;
mod control;
mod public_relay;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};
use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, ensure};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{Engine, engine::general_purpose as b64};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{Mutex, Semaphore, watch};
use tokio::time::{self, MissedTickBehavior, timeout};
use tokio_rustls::{TlsAcceptor, rustls};
use uuid::Uuid;
use willdeep_runtime_client::RuntimeClient;
use willdeep_runtime_protocol::RuntimeHealth;

pub(super) const PROTOCOL: &str = "mobile-gateway.v1";
const DESKTOP_NAME: &str = "MuseTerm";
const PAIR_TTL: Duration = Duration::from_secs(5 * 60);
const DEVICE_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const SEND_TTL: Duration = Duration::from_secs(15 * 60);
const IO_DEADLINE: Duration = Duration::from_secs(3);
const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(2);
const MAX_DEVICES: usize = 8;
const MAX_CONNECTIONS: usize = 16;
const MAX_PHONE_FRAME: usize = 96 * 1024;
const MAX_GRANTS: usize = 32;
const MAX_CREATES: usize = 64;
// Keep exact tombstones for the life of the pairing: evicting one would let
// a retry of that opaque UUID enter Runtime again.
const MAX_CREATE_HISTORY: usize = 4_096;
const CREATE_REGISTERED: &str = "session.create_registered";

#[derive(Clone, Copy, Default)]
struct Grant {
    send_until: Option<Instant>,
}

impl Grant {
    fn new(send: bool) -> Self {
        Self {
            send_until: send.then(|| Instant::now() + SEND_TTL),
        }
    }

    fn can_send(self) -> bool {
        self.send_until
            .is_some_and(|deadline| deadline > Instant::now())
    }
}

#[derive(Clone, Copy)]
enum CreateState {
    Pending { workspace: Uuid },
    Accepted,
}

struct DeviceView {
    grants: BTreeMap<Uuid, Grant>,
    create_workspace: Option<Uuid>,
}

struct Device {
    name: String,
    token_hash: [u8; 32],
    expires: Instant,
    expires_at: u64,
    terminal_creates: BTreeSet<Uuid>,
    grants: BTreeMap<Uuid, Grant>,
    create_workspace: Option<Uuid>,
    creates: BTreeMap<Uuid, CreateState>,
    retired_creates: BTreeSet<Uuid>,
    /// Dedicated mobile control only: this device may open a MuseTerm terminal.
    terminal_create: bool,
    /// Dedicated mobile control only: this device may control terminal tabs via the Mac brain.
    terminal_control: bool,
    last_selected: Option<Uuid>,
    changes: watch::Sender<u64>,
    /// Closing a dedicated device's lease terminates its in-flight turns.
    control_lease: Option<watch::Sender<()>>,
}

impl Device {
    fn new(name: String, token_hash: [u8; 32], expires: Instant) -> Self {
        Self {
            name,
            token_hash,
            expires,
            expires_at: access::unix_now()
                .unwrap_or(0)
                .saturating_add(expires.saturating_duration_since(Instant::now()).as_secs()),
            terminal_creates: BTreeSet::new(),
            grants: BTreeMap::new(),
            create_workspace: None,
            creates: BTreeMap::new(),
            retired_creates: BTreeSet::new(),
            terminal_create: false,
            terminal_control: false,
            last_selected: None,
            changes: watch::channel(0).0,
            control_lease: None,
        }
    }

    fn active(&self) -> bool {
        self.expires > Instant::now()
    }

    fn revision(&self) -> u64 {
        *self.changes.borrow()
    }

    fn invalidate(&self) {
        self.changes
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    fn can_start_create(&self) -> bool {
        self.grants.len() < MAX_GRANTS
            && self.creates.len() < MAX_CREATES
            && self.creates.len() + self.retired_creates.len() < MAX_CREATE_HISTORY
    }

    fn allows_terminal_create(&self) -> bool {
        self.terminal_create
    }

    fn allows_terminal_control(&self) -> bool {
        self.terminal_control
    }

    fn view(&self) -> DeviceView {
        DeviceView {
            grants: self.grants.clone(),
            create_workspace: self.create_workspace.filter(|_| self.can_start_create()),
        }
    }

    fn retire_creates(&mut self, mut matches: impl FnMut(Uuid, CreateState) -> bool) {
        self.creates.retain(|id, state| {
            if matches(*id, *state) {
                self.retired_creates.insert(*id);
                false
            } else {
                true
            }
        });
    }

    fn set_create_workspace(&mut self, workspace: Option<Uuid>) {
        if self.create_workspace != workspace {
            self.retire_creates(|_, state| matches!(state, CreateState::Pending { .. }));
            self.create_workspace = workspace;
        }
    }

    fn remember_snapshot_selection(&mut self, previous: Option<Uuid>, next: Option<Uuid>) {
        // Don't overwrite a newer explicit selection on a different connection.
        if self.last_selected.is_none() || self.last_selected == previous {
            self.last_selected = next;
        }
    }
}

struct Pairing {
    hash: [u8; 32],
    expires: Instant,
}

impl Pairing {
    fn issue(secret: &str, now: Instant, unix_seconds: u64) -> (Self, u64) {
        (
            Self {
                hash: hash(secret),
                expires: now + PAIR_TTL,
            },
            unix_seconds + PAIR_TTL.as_secs(),
        )
    }

    fn is_active_at(&self, now: Instant) -> bool {
        self.expires > now
    }
}

#[derive(Default)]
struct Registry {
    pairing: Option<Pairing>,
    devices: BTreeMap<Uuid, Device>,
}

struct Gateway {
    /// Isolated state and model lane. `None` keeps the legacy LAN/public modes unchanged.
    control: Option<Arc<control::Runtime>>,
    home: PathBuf,
    daemon_pid: u32,
    base_url: String,
    certificate_der: String,
    relay_room: Option<public_relay::Room>,
    registry: Mutex<Registry>,
    access_store: Option<access::Store>,
    sockets: Arc<Semaphore>,
    snapshot_projections: Arc<Semaphore>,
}

impl Gateway {
    fn save_access(&self, registry: &Registry) -> Result<(), access::SaveError> {
        self.access_store
            .as_ref()
            .map_or(Ok(()), |store| store.save(registry))
    }

    async fn reserve_tab_create(&self, id: Uuid, request: Uuid) -> Result<bool, &'static str> {
        let mut registry = self.registry.lock().await;
        let device = registry
            .devices
            .get_mut(&id)
            .filter(|d| d.active())
            .ok_or("unknown_device")?;
        if !device.terminal_create {
            return Err("terminal_create_not_authorized");
        }
        if device.terminal_creates.contains(&request) {
            return Ok(true);
        }
        if device.terminal_creates.len() >= MAX_CREATE_HISTORY {
            return Err("terminal_create_request_limit");
        }
        // Reserve durably before allowing a side effect. A cancellation or an
        // ambiguous response consumes this ID, preventing recreation after close.
        device.terminal_creates.insert(request);
        if let Err(error) = self.save_access(&registry) {
            if !error.committed() {
                registry
                    .devices
                    .get_mut(&id)
                    .expect("admitted device")
                    .terminal_creates
                    .remove(&request);
            }
            return Err(error.code());
        }
        Ok(false)
    }

    // This is the admission point for phone commands. Only synchronous state
    // transitions belong in the closure; never wait on Runtime, disk or a peer.
    async fn with_device<T>(&self, id: Uuid, f: impl FnOnce(&mut Device) -> T) -> Option<T> {
        let mut registry = self.registry.lock().await;
        registry.devices.get_mut(&id).filter(|d| d.active()).map(f)
    }

    async fn authorized<T>(
        &self,
        id: Uuid,
        revision: u64,
        f: impl FnOnce(&mut Device) -> T,
    ) -> Option<T> {
        self.with_device(id, |d| (d.revision() == revision).then(|| f(d)))
            .await
            .flatten()
    }

    // Reopen the configured private transport, but do not transfer grants to a
    // replacement Daemon automatically, even if the home directory is unchanged.
    async fn client(&self) -> Result<RuntimeClient> {
        ensure!(
            self.control.is_none(),
            "the dedicated mobile control Runtime never queries the ordinary Daemon"
        );
        let client = crate::daemon::desktop_event_client(&self.home)?;
        let status = chat::runtime(client.status()).await?;
        ensure!(
            status.pid == self.daemon_pid && status.status == RuntimeHealth::Ok,
            "original Runtime unavailable"
        );
        Ok(client)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    pairing_token: String,
    #[serde(default)]
    device_name: String,
}

fn hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn token() -> Result<String, &'static str> {
    let mut bytes = [0; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| "random_unavailable")?;
    Ok(b64::URL_SAFE_NO_PAD.encode(bytes))
}

/// Existing wire scripts consume top-level fields, while native mobile clients use the
/// Mobile Gateway envelope. Both represent the same response data, with no second auth path.
fn mobile_api_response(mut data: Value) -> Json<Value> {
    let native_data = data.clone();
    data["ok"] = Value::Bool(true);
    data["data"] = native_data;
    Json(data)
}

async fn health(State(gateway): State<Arc<Gateway>>) -> impl IntoResponse {
    let registry = gateway.registry.lock().await;
    let pairing_allowed = registry
        .pairing
        .as_ref()
        .is_some_and(|p| p.is_active_at(Instant::now()));
    (
        [(header::CACHE_CONTROL, "no-store")],
        mobile_api_response(json!({
            "status":"ok", "transport":"lan", "protocol_version":PROTOCOL,
            "desktop_name":DESKTOP_NAME, "pairing_allowed":pairing_allowed
        })),
    )
}

async fn claim(State(gateway): State<Arc<Gateway>>, Json(claim): Json<Claim>) -> Response {
    if claim.pairing_token.len() != 43 {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut registry = gateway.registry.lock().await;
    if !registry.pairing.as_ref().is_some_and(|pair| {
        pair.is_active_at(Instant::now())
            && bool::from(pair.hash.ct_eq(&hash(&claim.pairing_token)))
    }) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    registry.devices.retain(|_, device| device.active());
    if registry.devices.len() >= MAX_DEVICES {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let Ok(device_token) = token() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let id = Uuid::new_v4();
    let name: String = claim
        .device_name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let name = if name.is_empty() {
        "Android".into()
    } else {
        name
    };
    registry.pairing = None;
    let mut device = Device::new(
        name.clone(),
        hash(&device_token),
        Instant::now() + DEVICE_TTL,
    );
    if let Some(control) = &gateway.control {
        // Consume the code before awaiting the private disk and do not expose a
        // credential until the initial conversation is durably available.
        drop(registry);
        match control.prepare().await {
            Ok(initial) => device.last_selected = Some(initial),
            Err(error) => {
                eprintln!(
                    "mobile control: {}",
                    willdeep_core::judge::redact_credentials(&format!("{error:#}"))
                );
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
        }
        device.control_lease = Some(watch::channel(()).0);
        registry = gateway.registry.lock().await;
        if registry.devices.len() >= MAX_DEVICES {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    }
    registry.devices.insert(id, device);
    if let Err(error) = gateway.save_access(&registry) {
        if !error.committed() {
            registry.devices.remove(&id);
        }
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    (
        [(header::CACHE_CONTROL, "no-store")],
        mobile_api_response(json!({
            "device_id":id, "device_token":device_token, "desktop_name":DESKTOP_NAME,
            "protocol_version":PROTOCOL, "device":{"id":id, "name":name},
            "museterm_control":gateway.control.is_some()
        })),
    )
        .into_response()
}

async fn websocket(
    State(gateway): State<Arc<Gateway>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| v.len() == 43)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let digest = hash(token);
    let id = gateway
        .registry
        .lock()
        .await
        .devices
        .iter()
        .find_map(|(id, device)| {
            (device.active() && bool::from(digest.ct_eq(&device.token_hash))).then_some(*id)
        });
    let Some(id) = id else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Ok(permit) = gateway.sockets.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    upgrade
        .max_message_size(MAX_PHONE_FRAME)
        .max_frame_size(MAX_PHONE_FRAME)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            phone(gateway, id, socket).await;
        })
}

async fn close_revoked(socket: &mut WebSocket) {
    let close = Message::Close(Some(axum::extract::ws::CloseFrame {
        code: 1008,
        reason: "device revoked".into(),
    }));
    let _ = timeout(IO_DEADLINE, socket.send(close)).await;
}

async fn phone(gateway: Arc<Gateway>, id: Uuid, mut socket: WebSocket) {
    let Some((mut changes, expires, mut selected)) = gateway
        .with_device(id, |d| (d.changes.subscribe(), d.expires, d.last_selected))
        .await
    else {
        close_revoked(&mut socket).await;
        return;
    };
    let mut control_changes = gateway
        .control
        .as_ref()
        .map(|runtime| runtime.subscribe_changes());
    let mut refresh = time::interval(SNAPSHOT_INTERVAL);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_snapshot = None;
    loop {
        let request = tokio::select! {
            _ = time::sleep_until(expires.into()) => break,
            _ = refresh.tick() => None,
            changed = changes.changed() => if changed.is_ok() { None } else { break; },
            changed = async {
                match control_changes.as_mut() {
                    Some(rx) => rx.changed().await.is_ok(),
                    None => std::future::pending().await,
                }
            } => if changed { None } else { break; },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<chat::PhoneRequest>(&text) {
                    Ok(request) => Some(request),
                    Err(_) => return,
                },
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => return,
            },
        };
        let snapshot_id = match request {
            Some(request) if request.kind == "session.list" => {
                if let Some(runtime) = &gateway.control
                    && runtime.terminal_tabs_supported()
                {
                    let _ =
                        time::timeout(Duration::from_secs(3), runtime.terminal_tabs(None)).await;
                }
                Some(request.id)
            }
            Some(request) => {
                let Some((revision, lease, terminal_create, terminal_control)) = gateway
                    .with_device(id, |d| {
                        (
                            d.revision(),
                            d.control_lease.clone(),
                            d.allows_terminal_create(),
                            d.allows_terminal_control(),
                        )
                    })
                    .await
                else {
                    break;
                };
                let command = async {
                    if let Some(runtime) = &gateway.control {
                        let tab_create_replayed = if matches!(
                            request.kind.as_str(),
                            "museterm.tabs.create" | "session.create"
                        ) && request.session_id.is_none()
                            && chat::empty_payload(&request.payload)
                            && runtime.terminal_tabs_supported()
                        {
                            match gateway.reserve_tab_create(id, request.id).await {
                                Ok(replayed) => replayed,
                                Err(code) => {
                                    if request.kind == "session.create" {
                                        return chat::receipt(
                                            "ack",
                                            request.id,
                                            request.id,
                                            "session.create",
                                            "rejected",
                                            None,
                                        );
                                    }
                                    return chat::error(&request, code);
                                }
                            }
                        } else {
                            false
                        };
                        let device = DeviceControl {
                            expires,
                            lease,
                            terminal_create,
                            terminal_control,
                            tab_create_replayed,
                        };
                        control::command_for(&device, runtime, id, &mut selected, request).await
                    } else {
                        chat::command(&gateway, id, revision, &mut selected, request).await
                    }
                };
                let Some(reply) = while_authorized(&mut changes, revision, expires, command).await
                else {
                    break;
                };
                if gateway.control.is_some()
                    && gateway
                        .authorized(id, revision, |d| d.last_selected = selected)
                        .await
                        .is_none()
                {
                    break;
                }
                match send_current(&mut socket, &mut changes, revision, expires, reply).await {
                    FrameResult::Sent => {}
                    FrameResult::Stale => break,
                    FrameResult::Closed => return,
                }
                None
            }
            None => None,
        };
        // Retain an explicit list's correlation ID when authorization changes
        // while its snapshot is being computed. Never send the obsolete view.
        loop {
            let Some((revision, view, terminal_create, terminal_control)) = gateway
                .with_device(id, |d| {
                    (
                        d.revision(),
                        d.view(),
                        d.allows_terminal_create(),
                        d.allows_terminal_control(),
                    )
                })
                .await
            else {
                close_revoked(&mut socket).await;
                return;
            };
            let mut next = selected;
            let project = async {
                if let Some(runtime) = &gateway.control {
                    control::snapshot_for(runtime, terminal_create, terminal_control, &mut next)
                        .await
                } else {
                    chat::snapshot(&gateway, view, &mut next).await
                }
            };
            let Some(snapshot) = while_authorized(&mut changes, revision, expires, project).await
            else {
                continue;
            };
            if gateway
                .authorized(id, revision, |d| {
                    d.remember_snapshot_selection(selected, next)
                })
                .await
                .is_none()
            {
                continue;
            }
            if snapshot_id.is_some() || last_snapshot.as_ref() != Some(&snapshot) {
                let frame = chat::envelope(
                    "state.snapshot",
                    snapshot_id.unwrap_or_else(Uuid::new_v4),
                    next,
                    snapshot.clone(),
                );
                match send_current(&mut socket, &mut changes, revision, expires, frame).await {
                    FrameResult::Sent => last_snapshot = Some(snapshot),
                    FrameResult::Stale => continue,
                    FrameResult::Closed => return,
                }
            }
            selected = next;
            break;
        }
    }
    if gateway.with_device(id, |_| ()).await.is_none() {
        close_revoked(&mut socket).await;
    }
}

/// Authority copied out of the registry for one dedicated-lane command.
pub(super) struct DeviceControl {
    pub(super) expires: Instant,
    pub(super) lease: Option<watch::Sender<()>>,
    /// Dedicated control lane only: this device may open a MuseTerm terminal.
    pub(super) terminal_create: bool,
    /// Dedicated control lane only: this device may control terminal tabs via the Mac brain.
    pub(super) terminal_control: bool,
    pub(super) tab_create_replayed: bool,
}

async fn while_authorized<T>(
    changes: &mut watch::Receiver<u64>,
    revision: u64,
    expires: Instant,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = time::sleep_until(expires.into()) => None,
        _ = changes.wait_for(|r| *r != revision) => None,
        result = work => Some(result),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum FrameResult {
    Sent,
    Stale,
    Closed,
}

async fn send_current(
    socket: &mut WebSocket,
    changes: &mut watch::Receiver<u64>,
    revision: u64,
    expires: Instant,
    frame: Value,
) -> FrameResult {
    let text = frame.to_string();
    if expires <= Instant::now() || *changes.borrow() != revision {
        return FrameResult::Stale;
    }
    // An already delivered frame can't be recalled. If a send is still in
    // flight when rights change, drop the socket rather than flushing old data.
    match while_authorized(
        changes,
        revision,
        expires,
        timeout(IO_DEADLINE, socket.send(Message::Text(text.into()))),
    )
    .await
    {
        Some(Ok(Ok(()))) => FrameResult::Sent,
        _ => FrameResult::Closed,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Admin {
    id: String,
    action: String,
    device_id: Option<Uuid>,
    session_id: Option<Uuid>,
    workspace_id: Option<Uuid>,
    #[serde(default)]
    send: bool,
    #[serde(default)]
    tabs: Option<Vec<control::model::TabSummary>>,
}

async fn manage(gateway: &Gateway, request: &Admin) -> Result<Value, &'static str> {
    if let Some(control) = &gateway.control {
        return manage_control(gateway, control, request).await;
    }
    match request.action.as_str() {
        "sessions" => return chat::local_sessions(gateway).await,
        "workspaces" => return chat::local_workspaces(gateway).await,
        "create" => {
            let workspace = request.workspace_id.ok_or("workspace_required")?;
            let id = request.id.parse().map_err(|_| "invalid_request_id")?;
            let session = chat::create(gateway, workspace, id, id).await?;
            return Ok(json!({"session_id":session}));
        }
        "stop" => return Ok(json!({"stopping":true})),
        "grant" => {
            chat::check_session(gateway, request.session_id.ok_or("session_required")?).await?
        }
        "grant_create" => {
            chat::check_workspace(gateway, request.workspace_id.ok_or("workspace_required")?)
                .await?
        }
        _ => {}
    }
    let mut registry = gateway.registry.lock().await;
    registry.devices.retain(|_, device| device.active());
    match request.action.as_str() {
        "pair" => {
            let secret = token()?;
            let unix_seconds = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "clock_unavailable")?
                .as_secs();
            let (pairing, expires) = Pairing::issue(&secret, Instant::now(), unix_seconds);
            registry.pairing = Some(pairing);
            let mut data = json!({"base_url":gateway.base_url, "pairing_token":secret,
                "protocol_version":PROTOCOL, "desktop_name":DESKTOP_NAME,
                "expires_at":willdeep_core::session::format_iso8601(expires),
                "certificate_der":gateway.certificate_der});
            if let Some(room) = &gateway.relay_room {
                data["relay_room"] = json!(room.id);
                data["relay_token"] = json!(room.token);
            }
            return Ok(data);
        }
        "devices" => {
            return Ok(json!({"devices":registry.devices.iter().map(|(id, d)| {
            let grants: Vec<_> = d.grants.iter().map(|(session, grant)| {
                json!({"session_id":session, "can_send":grant.can_send()})
            }).collect();
            let first = d.grants.first_key_value();
            json!({"id":id,"name":d.name,"session_id":first.map(|(id, _)| id.to_string()).unwrap_or_default(),
                "can_send":first.is_some_and(|(_, g)| g.can_send()),"grants":grants,
                "create_workspace_id":d.create_workspace.map(|id| id.to_string()).unwrap_or_default()})
        }).collect::<Vec<_>>()}));
        }
        "revoke" => {
            let id = request.device_id.ok_or("device_required")?;
            registry
                .devices
                .remove(&id)
                .ok_or("unknown_device")?
                .invalidate();
        }
        "grant" | "unshare" | "grant_create" | "revoke_create" => {
            let id = request.device_id.ok_or("device_required")?;
            let device = registry.devices.get_mut(&id).ok_or("unknown_device")?;
            match request.action.as_str() {
                "grant" => {
                    let session = request.session_id.ok_or("session_required")?;
                    if device.grants.len() >= MAX_GRANTS && !device.grants.contains_key(&session) {
                        return Err("grant_limit");
                    }
                    device.grants.insert(session, Grant::new(request.send));
                }
                "unshare" => {
                    if let Some(session) = request.session_id {
                        device.grants.remove(&session);
                    } else {
                        device.grants.clear();
                    }
                    device.retire_creates(|request_id, _| {
                        request
                            .session_id
                            .is_none_or(|session| chat::derived_session(id, request_id) == session)
                    });
                }
                "grant_create" => device.set_create_workspace(request.workspace_id),
                "revoke_create" => device.set_create_workspace(None),
                _ => unreachable!(),
            }
            device.invalidate();
        }
        _ => return Err("unsupported_action"),
    }
    Ok(json!({}))
}

/// Control lane management. There is no workspace registration, no per-session
/// share and no conversation grant: a successful claim owns the chat space, and
/// revoking the device tears its turns down with the sender. Opening a MuseTerm
/// terminal tab stays a separate per-device grant, never implied by the claim.
async fn manage_control(
    gateway: &Gateway,
    control: &control::Runtime,
    request: &Admin,
) -> Result<Value, &'static str> {
    match request.action.as_str() {
        "sessions" => return Ok(control.local_sessions().await),
        // Ordinary WillDeep workspaces are never projected to this phone.
        "workspaces" => return Ok(json!({"workspaces":[]})),
        "create" => {
            let id = request.id.parse().map_err(|_| "invalid_request_id")?;
            let session = control.create_admin(id).await?;
            return Ok(json!({"session_id":session}));
        }
        "push_tabs" => {
            let tabs = request.tabs.clone().ok_or("tabs_required")?;
            let count = control.apply_pushed_tabs(tabs).await?;
            return Ok(json!({"count":count}));
        }
        "stop" => return Ok(json!({"stopping":true})),
        _ => {}
    }
    let mut registry = gateway.registry.lock().await;
    registry.devices.retain(|_, device| device.active());
    match request.action.as_str() {
        "pair" => {
            let secret = token()?;
            let unix_seconds = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "clock_unavailable")?
                .as_secs();
            let (pairing, expires) = Pairing::issue(&secret, Instant::now(), unix_seconds);
            registry.pairing = Some(pairing);
            let mut data = json!({"base_url":gateway.base_url, "pairing_token":secret,
                "protocol_version":PROTOCOL, "desktop_name":DESKTOP_NAME,
                "museterm_control":true,
                "expires_at":willdeep_core::session::format_iso8601(expires),
                "certificate_der":gateway.certificate_der});
            if let Some(room) = &gateway.relay_room {
                data["relay_room"] = json!(room.id);
                data["relay_token"] = json!(room.token);
            }
            Ok(data)
        }
        "devices" => Ok(
            json!({"devices":registry.devices.iter().map(|(id, d)| json!({
                "id":id,"name":d.name,"session_id":"","can_send":d.control_lease.is_some(),
                "can_create_terminal_tab":d.allows_terminal_create(),
                "can_control_terminal":d.allows_terminal_control(),
                "grants":[],"create_workspace_id":""
            })).collect::<Vec<_>>()}),
        ),
        "revoke" => {
            let id = request.device_id.ok_or("device_required")?;
            let device = registry.devices.remove(&id).ok_or("unknown_device")?;
            let saved = gateway.save_access(&registry);
            if let Err(error) = saved
                && !error.committed()
            {
                registry.devices.insert(id, device);
                return Err(error.code());
            }
            device.invalidate();
            drop(device);
            drop(registry);
            control.revoke(id).await;
            saved.map_err(access::SaveError::code)?;
            Ok(json!({}))
        }
        // Sending is part of the paired space; there is nothing to grant or share.
        // Opening a terminal tab stays an explicit per-device grant.
        "grant_terminal_create" | "revoke_terminal_create" => {
            let id = request.device_id.ok_or("device_required")?;
            let device = registry.devices.get_mut(&id).ok_or("unknown_device")?;
            let previous = device.terminal_create;
            device.terminal_create = request.action == "grant_terminal_create";
            if let Err(error) = gateway.save_access(&registry) {
                if !error.committed() {
                    registry
                        .devices
                        .get_mut(&id)
                        .expect("grant target")
                        .terminal_create = previous;
                } else {
                    registry
                        .devices
                        .get(&id)
                        .expect("grant target")
                        .invalidate();
                }
                return Err(error.code());
            }
            registry
                .devices
                .get(&id)
                .expect("grant target")
                .invalidate();
            Ok(json!({}))
        }
        "grant_terminal_control" | "revoke_terminal_control" => {
            let id = request.device_id.ok_or("device_required")?;
            let device = registry.devices.get_mut(&id).ok_or("unknown_device")?;
            let previous = device.terminal_control;
            device.terminal_control = request.action == "grant_terminal_control";
            if let Err(error) = gateway.save_access(&registry) {
                if !error.committed() {
                    registry
                        .devices
                        .get_mut(&id)
                        .expect("grant target")
                        .terminal_control = previous;
                } else {
                    registry
                        .devices
                        .get(&id)
                        .expect("grant target")
                        .invalidate();
                }
                return Err(error.code());
            }
            registry
                .devices
                .get(&id)
                .expect("grant target")
                .invalidate();
            Ok(json!({}))
        }
        "grant" | "unshare" | "grant_create" | "revoke_create" => Err("unsupported_action"),
        _ => Err("unsupported_action"),
    }
}

fn write_line(value: &Value) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    writeln!(out)?;
    out.flush().context("flush gateway management response")
}

async fn management(gateway: Arc<Gateway>) -> Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(request) = serde_json::from_str::<Admin>(&line) else {
            continue;
        };
        let reply = match manage(&gateway, &request).await {
            Ok(data) => json!({"id":request.id,"ok":true,"data":data}),
            Err(error) => json!({"id":request.id,"ok":false,"error":error}),
        };
        write_line(&reply)?;
        if request.action == "stop" {
            break;
        }
    }
    Ok(())
}

fn on_link(bound: Ipv4Addr, peer: SocketAddr) -> bool {
    let SocketAddr::V4(peer) = peer else {
        return false;
    };
    if bound.is_loopback() {
        return peer.ip().is_loopback();
    }
    peer.ip().is_private() && bound.octets()[..3] == peer.ip().octets()[..3]
}

pub(crate) async fn serve(bind: SocketAddrV4) -> Result<()> {
    ensure!(
        bind.ip().is_loopback() || bind.ip().is_private(),
        "bind a private IPv4 address"
    );
    serve_gateway(bind, None, None, None).await
}

pub(crate) async fn serve_public(relay_origin: Option<&str>) -> Result<()> {
    let origin = public_relay::Origin::parse(relay_origin)?;
    serve_gateway(
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
        Some(origin),
        None,
        None,
    )
    .await
}

/// The dedicated phone workspace. Its state is the private Runtime home; the
/// ordinary Daemon is neither contacted nor started.
pub(crate) async fn serve_control(
    state_dir: &std::path::Path,
    helper: &std::path::Path,
    relay_origin: Option<&str>,
    access_epoch: Option<Uuid>,
) -> Result<()> {
    let origin = public_relay::Origin::parse(relay_origin)?;
    let provider_source = crate::config::default_config_path()?;
    let control = Arc::new(
        control::Runtime::open(state_dir, helper, &provider_source)
            .await
            .context("prepare the dedicated MuseTerm mobile control Runtime")?,
    );
    serve_gateway(
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
        Some(origin),
        Some(control),
        access_epoch,
    )
    .await
}

async fn serve_gateway(
    bind: SocketAddrV4,
    public: Option<public_relay::Origin>,
    control: Option<Arc<control::Runtime>>,
    access_epoch: Option<Uuid>,
) -> Result<()> {
    ensure!(
        !std::io::stdin().is_terminal(),
        "mobile gateway requires a private management pipe"
    );
    let home = match &control {
        Some(control) => control.home.clone(),
        None => crate::config::willdeep_home()?,
    };
    let daemon_pid = match &control {
        Some(_) => 0,
        None => {
            let client = crate::daemon::desktop_event_client(&home)
                .context("WillDeep Runtime is not running")?;
            let health = chat::runtime(client.status()).await?;
            ensure!(
                health.status == RuntimeHealth::Ok,
                "WillDeep Runtime is not ready"
            );
            let capabilities = chat::runtime(client.capabilities(None)).await?;
            ensure!(
                capabilities
                    .operations
                    .iter()
                    .any(|op| op == CREATE_REGISTERED),
                "WillDeep Runtime lacks registered-workspace creation"
            );
            health.pid
        }
    };

    let access_store = match access_epoch {
        Some(epoch) => {
            ensure!(
                control.is_some() && public.is_some(),
                "access epoch requires the dedicated control lane"
            );
            let origin_key = match public.as_ref().expect("public lane") {
                public_relay::Origin::Public => "public".to_owned(),
                public_relay::Origin::Loopback(port) => format!("loopback:{port}"),
            };
            Some(access::Store::open(&home, epoch, &origin_key)?)
        }
        None => None,
    };
    let (certificate, private_key) = match &access_store {
        Some(store) => store.tls(),
        None => {
            let key = rcgen::KeyPair::generate()?;
            let cert =
                rcgen::CertificateParams::new(vec![bind.ip().to_string()])?.self_signed(&key)?;
            (cert.der().to_vec(), key.serialize_der())
        }
    };
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![rustls::pki_types::CertificateDer::from(certificate.clone())],
        rustls::pki_types::PrivatePkcs8KeyDer::from(private_key).into(),
    )?;
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .context("bind mobile gateway")?;
    let endpoint = listener.local_addr()?;
    let (room, relay) = if let Some(origin) = public {
        let room = match &access_store {
            Some(store) => store.room(),
            None => public_relay::Room::generate()?,
        };
        let relay = public_relay::Relay::connect(origin, &room).await?;
        (Some(room), Some(relay))
    } else {
        (None, None)
    };
    let registry = match &access_store {
        Some(store) => {
            let registry = store.registry()?;
            // Durably quarantine expired or clock-anomalous device records before
            // publishing a ready gateway; they must not revive on a later restart.
            store.save(&registry)?;
            registry
        }
        None => Registry::default(),
    };
    let control_lane = control.is_some();
    let control_runtime = control.clone();
    let gateway = Arc::new(Gateway {
        control,
        home,
        daemon_pid,
        base_url: format!("https://{endpoint}"),
        certificate_der: b64::STANDARD.encode(&certificate),
        relay_room: room,
        registry: Mutex::new(registry),
        access_store,
        sockets: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        snapshot_projections: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
    });
    let app = Router::new()
        .route("/mobile/health", get(health_endpoint))
        .route("/mobile/pair/claim", post(claim))
        .route("/mobile/ws", get(websocket))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(gateway.clone());
    write_line(&json!({"type":"ready","base_url":gateway.base_url,
        "museterm_control":control_lane}))?;
    let gateway = async {
        tokio::select! {
            result = management(gateway) => result,
            result = serve_tls(listener, *bind.ip(), acceptor, app) => result,
        }
    };
    let result = match relay {
        Some(relay) => {
            let (stop, stopping) = tokio::sync::oneshot::channel();
            let relay = relay.run(endpoint, stopping);
            tokio::pin!(relay);
            tokio::select! {
                result = &mut relay => result,
                result = gateway => {
                    let _ = stop.send(());
                    result.and(relay.await)
                }
            }
        }
        None => gateway.await,
    };
    if let Some(control) = control_runtime {
        // Close the lane only after the relay and management pipe are done:
        // no accepted turn may be left running (or billed) without a reader.
        control.shutdown().await;
    }
    result
}

// Do not let idle TLS handshakes create unbounded worker tasks.
async fn serve_tls(
    listener: tokio::net::TcpListener,
    bound: Ipv4Addr,
    acceptor: TlsAcceptor,
    app: Router,
) -> Result<()> {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (stream, peer) = listener.accept().await.context("accept LAN connection")?;
        if !on_link(bound, peer) {
            continue;
        }
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let (acceptor, app) = (acceptor.clone(), app.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let Ok(Ok(tls)) = timeout(IO_DEADLINE, acceptor.accept(stream)).await else {
                return;
            };
            let io = hyper_util::rt::TokioIo::new(tls);
            let service = hyper_util::service::TowerToHyperService::new(app);
            let builder = hyper::server::conn::http1::Builder::new();
            let _ = timeout(
                Duration::from_secs(30),
                builder.serve_connection(io, service).with_upgrades(),
            )
            .await;
        });
    }
}

use health as health_endpoint;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn authorization_rechecks_expiry_and_ignores_unrelated_device_changes() {
        let gateway = Gateway {
            control: None,
            home: PathBuf::new(),
            daemon_pid: 0,
            base_url: String::new(),
            certificate_der: String::new(),
            relay_room: None,
            registry: Mutex::new(Registry::default()),
            access_store: None,
            sockets: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            snapshot_projections: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        };
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        {
            let mut registry = gateway.registry.lock().await;
            for id in [first, second] {
                registry.devices.insert(
                    id,
                    Device::new(String::new(), [0; 32], Instant::now() + DEVICE_TTL),
                );
            }
        }
        let (revision, changes) = gateway
            .with_device(first, |d| (d.revision(), d.changes.subscribe()))
            .await
            .unwrap();
        gateway
            .with_device(second, |d| d.invalidate())
            .await
            .unwrap();
        assert!(!changes.has_changed().unwrap());
        assert_eq!(gateway.authorized(first, revision, |_| ()).await, Some(()));
        gateway
            .with_device(first, |d| d.invalidate())
            .await
            .unwrap();
        assert!(changes.has_changed().unwrap());
        assert_eq!(gateway.authorized(first, revision, |_| ()).await, None);
        let revision = gateway
            .with_device(first, |d| {
                d.expires = Instant::now();
                d.revision()
            })
            .await
            .unwrap();
        assert_eq!(gateway.authorized(first, revision, |_| ()).await, None);
    }

    #[tokio::test]
    async fn stalled_snapshot_is_cancelled_by_revocation_or_expiry() {
        let (tx, mut rx) = watch::channel(0);
        let deadline = Instant::now() + DEVICE_TTL;
        let (started, entered) = tokio::sync::oneshot::channel();
        let waiting = tokio::spawn(async move {
            while_authorized(&mut rx, 0, deadline, async {
                let _ = started.send(());
                std::future::pending::<()>().await;
            })
            .await
        });
        entered.await.unwrap();
        tx.send_replace(1);
        assert_eq!(timeout(IO_DEADLINE, waiting).await.unwrap().unwrap(), None);

        let mut rx = tx.subscribe();
        assert_eq!(
            while_authorized(&mut rx, 1, Instant::now(), std::future::pending::<()>()).await,
            None
        );
    }

    #[test]
    fn saves_automatic_selection_without_overwriting_another_connection() {
        let mut device = Device::new(String::new(), [0; 32], Instant::now() + DEVICE_TTL);
        let (original, fallback, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        device.last_selected = Some(original);
        device.remember_snapshot_selection(Some(original), Some(fallback));
        assert_eq!(device.last_selected, Some(fallback));
        device.remember_snapshot_selection(Some(original), Some(other));
        assert_eq!(device.last_selected, Some(fallback));
    }

    #[test]
    fn pairing_deadline_matches_five_minute_display_and_claim_window() {
        let now = Instant::now();
        let wall_seconds = 1_900_000_000;
        let (pairing, wall_expiry) = Pairing::issue("test-only", now, wall_seconds);
        assert_eq!(wall_expiry - wall_seconds, 300);
        assert!(pairing.is_active_at(now + Duration::from_secs(299)));
        assert!(!pairing.is_active_at(now + Duration::from_secs(300)));
        assert!(!pairing.is_active_at(now + Duration::from_secs(301)));
    }

    #[test]
    fn lan_listener_rejects_other_networks() {
        let local = Ipv4Addr::new(192, 168, 1, 23);
        assert!(on_link(local, "192.168.1.42:1234".parse().unwrap()));
        assert!(!on_link(local, "192.168.2.42:1234".parse().unwrap()));
        assert!(!on_link(local, "192.0.2.15:1234".parse().unwrap()));
        assert!(on_link(
            Ipv4Addr::LOCALHOST,
            "127.0.0.1:1234".parse().unwrap()
        ));
    }
}

#[cfg(all(test, unix))]
mod control_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture_tool(name: &str) -> String {
        format!(
            r#"{{"name":"{name}","description":"fixture {name}","inputSchema":{{"type":"object","properties":{{}}}}}}"#
        )
    }

    fn helper_script() -> String {
        let listed = ["list_tabs", "get_agent_state", "bind_agent"]
            .map(fixture_tool)
            .join(",");
        format!(
            r#"#!/bin/sh
n=0
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      n=$((n+1))
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":"2025-06-18","capabilities":{{}},"serverInfo":{{"name":"fixture","version":"0"}}}}}}\n' "$n" ;;
    *'"method":"tools/list"'*)
      n=$((n+1))
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"tools":[{listed}]}}}}\n' "$n" ;;
    *'"method":"tools/call"'*)
      n=$((n+1))
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"tabs"}}],"isError":false}}}}\n' "$n" ;;
  esac
done
"#
        )
    }

    async fn harness() -> (PathBuf, Arc<Gateway>) {
        let root = std::env::temp_dir().join(format!("willdeep-control-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let helper = root.join("helper.sh");
        std::fs::write(&helper, helper_script()).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let provider = root.join("config.toml");
        std::fs::write(
            &provider,
            "default_provider = \"fixture\"\n[providers.fixture]\nprovider = \"openai-compatible\"\n\
             api_base = \"http://127.0.0.1:9/v1\"\napi_key = \"test\"\nmodel = \"fixture\"\n",
        )
        .unwrap();
        let runtime = Arc::new(
            control::Runtime::open(&root.join("state"), &helper, &provider)
                .await
                .unwrap(),
        );
        let gateway = Arc::new(Gateway {
            control: Some(runtime),
            home: root.join("state"),
            daemon_pid: 0,
            base_url: "https://127.0.0.1:1".into(),
            certificate_der: String::new(),
            relay_room: None,
            registry: Mutex::new(Registry::default()),
            access_store: None,
            sockets: Arc::new(Semaphore::new(1)),
            snapshot_projections: Arc::new(Semaphore::new(1)),
        });
        (root, gateway)
    }

    fn admin(action: &str, id: &str) -> Admin {
        Admin {
            id: id.into(),
            action: action.into(),
            device_id: None,
            session_id: None,
            workspace_id: None,
            send: false,
            tabs: None,
        }
    }

    async fn pair(gateway: &Arc<Gateway>) -> String {
        manage(gateway, &admin("pair", "pair")).await.unwrap()["pairing_token"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn claim_with(gateway: &Arc<Gateway>, token: &str) {
        let response = claim(
            State(gateway.clone()),
            Json(Claim {
                pairing_token: token.into(),
                device_name: "fixture".into(),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    async fn conversation_ids(gateway: &Arc<Gateway>) -> Vec<Uuid> {
        let data = manage(gateway, &admin("sessions", "list")).await.unwrap();
        data["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|session| session["id"].as_str().unwrap().parse().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn first_claim_seeds_one_empty_conversation_and_reconnect_keeps_it() {
        let (root, gateway) = harness().await;
        claim_with(&gateway, &pair(&gateway).await).await;
        let first = conversation_ids(&gateway).await;
        assert_eq!(first.len(), 1);
        assert_eq!(
            gateway.registry.lock().await.devices.len(),
            1,
            "claim registers exactly one device"
        );
        // A fresh short code is a reconnect of the same phone: the space is
        // already prepared and must not gain another empty conversation.
        claim_with(&gateway, &pair(&gateway).await).await;
        assert_eq!(conversation_ids(&gateway).await, first);
        let runtime = gateway.control.as_ref().unwrap();
        let mut selected = None;
        let snapshot = control::snapshot(runtime, &mut selected).await;
        assert_eq!(snapshot["museterm_control"], true);
        assert_eq!(snapshot["museterm_lan"], true);
        assert_eq!(snapshot["can_send"], true);
        assert_eq!(snapshot["can_create"], true);
        assert_eq!(snapshot["sessions"].as_array().unwrap().len(), 1);
        assert!(snapshot["messages"].as_array().unwrap().is_empty());
        assert_eq!(selected, Some(first[0]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn new_conversations_are_idempotent_and_never_ordinary_workspaces() {
        let (root, gateway) = harness().await;
        claim_with(&gateway, &pair(&gateway).await).await;
        let request = Uuid::new_v4().to_string();
        let first =
            manage(&gateway, &admin("create", &request)).await.unwrap()["session_id"].clone();
        let again =
            manage(&gateway, &admin("create", &request)).await.unwrap()["session_id"].clone();
        assert_eq!(first, again);
        assert_eq!(conversation_ids(&gateway).await.len(), 2);
        assert_eq!(
            manage(&gateway, &admin("workspaces", "w")).await.unwrap()["workspaces"],
            json!([])
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn the_control_lane_never_reaches_the_ordinary_daemon_or_unleased_input() {
        let (root, gateway) = harness().await;
        assert!(gateway.client().await.is_err());
        claim_with(&gateway, &pair(&gateway).await).await;
        let runtime = gateway.control.as_ref().unwrap();
        let session = conversation_ids(&gateway).await[0];
        // Paired devices send without a separate per-session grant, but a device
        // whose lease was revoked (or absent) is refused before any model call.
        let request: chat::PhoneRequest = serde_json::from_value(json!({
            "id": Uuid::new_v4(), "type": "message.send", "session_id": session,
            "payload": {"text": "hello"}
        }))
        .unwrap();
        let device = DeviceControl {
            expires: Instant::now() + Duration::from_secs(60),
            lease: None,
            terminal_create: false,
            terminal_control: false,
            tab_create_replayed: false,
        };
        let reply =
            control::command_for(&device, runtime, Uuid::new_v4(), &mut None, request).await;
        assert_eq!(reply["type"], "error");
        assert_eq!(reply["payload"]["message"], "send_not_authorized");
        let _ = std::fs::remove_dir_all(root);
    }

    /// The fixture helper predates the tab lane, so this Mac keeps the feature
    /// closed rather than failing per request.
    #[tokio::test]
    async fn an_old_mac_keeps_terminal_tabs_closed_instead_of_failing_per_request() {
        let (root, gateway) = harness().await;
        claim_with(&gateway, &pair(&gateway).await).await;
        let runtime = gateway.control.as_ref().unwrap();
        assert!(!runtime.terminal_tabs_supported());
        let mut selected = None;
        let snapshot = control::snapshot(runtime, &mut selected).await;
        assert_eq!(snapshot["museterm_terminal_tabs"], false);
        for kind in ["museterm.tabs.list", "museterm.tabs.create"] {
            let request: chat::PhoneRequest = serde_json::from_value(json!({
                "id": Uuid::new_v4(), "type": kind, "payload": {}
            }))
            .unwrap();
            let device = DeviceControl {
                expires: Instant::now() + Duration::from_secs(60),
                lease: None,
                terminal_create: true,
                terminal_control: false,
                tab_create_replayed: false,
            };
            let reply =
                control::command_for(&device, runtime, Uuid::new_v4(), &mut selected, request)
                    .await;
            assert_eq!(reply["type"], "error");
            assert_eq!(reply["payload"]["message"], "terminal_tabs_unsupported");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn terminal_create_needs_its_own_per_device_grant_and_is_reported_in_devices() {
        let (root, gateway) = harness().await;
        claim_with(&gateway, &pair(&gateway).await).await;
        // The first paired device is the only one, so it is the grant target.
        let device_id = gateway
            .registry
            .lock()
            .await
            .devices
            .keys()
            .copied()
            .next()
            .expect("the claim registered one device");
        async fn first_row(gateway: &Arc<Gateway>) -> Value {
            manage(gateway, &admin("devices", "devices")).await.unwrap()["devices"]
                .as_array()
                .unwrap()
                .first()
                .unwrap()
                .clone()
        }
        assert_eq!(
            first_row(&gateway).await["can_create_terminal_tab"],
            false,
            "a claim never grants a terminal"
        );
        let grant = Admin {
            id: "grant".into(),
            action: "grant_terminal_create".into(),
            device_id: Some(device_id),
            session_id: None,
            workspace_id: None,
            send: false,
            tabs: None,
        };
        manage(&gateway, &grant).await.unwrap();
        assert_eq!(first_row(&gateway).await["can_create_terminal_tab"], true);
        // The helper's absence is what closes the feature on this Mac, not the
        // missing grant, so the grant alone must not open a tab.
        let runtime = gateway.control.as_ref().unwrap();
        assert!(!runtime.terminal_tabs_supported());
        manage(
            &gateway,
            &Admin {
                id: "revoke".into(),
                action: "revoke_terminal_create".into(),
                device_id: grant.device_id,
                session_id: None,
                workspace_id: None,
                send: false,
                tabs: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(first_row(&gateway).await["can_create_terminal_tab"], false);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn access_commit_failures_keep_memory_and_visible_permissions_consistent() {
        let (root, mut gateway) = harness().await;
        let epoch = Uuid::new_v4();
        let home = gateway.home.clone();
        Arc::get_mut(&mut gateway).unwrap().access_store =
            Some(access::Store::open(&home, epoch, "fixture").unwrap());
        claim_with(&gateway, &pair(&gateway).await).await;
        let device_id = *gateway.registry.lock().await.devices.keys().next().unwrap();
        let store = gateway.access_store.as_ref().unwrap();
        let request = |action: &str| Admin {
            id: "fault".into(),
            action: action.into(),
            device_id: Some(device_id),
            session_id: None,
            workspace_id: None,
            send: false,
            tabs: None,
        };
        for (action, before) in [
            ("grant_terminal_create", false),
            ("revoke_terminal_create", true),
        ] {
            store.inject_failure(1);
            assert_eq!(
                manage(&gateway, &request(action)).await.unwrap_err(),
                "access_state_not_saved"
            );
            assert_eq!(
                gateway.registry.lock().await.devices[&device_id].terminal_create,
                before
            );
            let disk = access::Store::open(&home, epoch, "fixture")
                .unwrap()
                .registry()
                .unwrap();
            assert_eq!(disk.devices[&device_id].terminal_create, before);
            store.inject_failure(2);
            assert_eq!(
                manage(&gateway, &request(action)).await.unwrap_err(),
                "access_state_commit_uncertain"
            );
            assert_eq!(
                gateway.registry.lock().await.devices[&device_id].terminal_create,
                !before
            );
            let disk = access::Store::open(&home, epoch, "fixture")
                .unwrap()
                .registry()
                .unwrap();
            assert_eq!(disk.devices[&device_id].terminal_create, !before);
        }
        store.inject_failure(1);
        assert_eq!(
            manage(&gateway, &request("revoke")).await.unwrap_err(),
            "access_state_not_saved"
        );
        assert!(
            gateway
                .registry
                .lock()
                .await
                .devices
                .contains_key(&device_id)
        );
        store.inject_failure(2);
        assert_eq!(
            manage(&gateway, &request("revoke")).await.unwrap_err(),
            "access_state_commit_uncertain"
        );
        assert!(
            !gateway
                .registry
                .lock()
                .await
                .devices
                .contains_key(&device_id)
        );
        assert!(
            access::Store::open(&home, epoch, "fixture")
                .unwrap()
                .registry()
                .unwrap()
                .devices
                .is_empty()
        );
        gateway.control.as_ref().unwrap().shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn terminal_control_grant_toggles_per_device_and_reports_in_devices() {
        let (root, gateway) = harness().await;
        claim_with(&gateway, &pair(&gateway).await).await;
        let device_id = *gateway.registry.lock().await.devices.keys().next().unwrap();
        let devices = manage(&gateway, &admin("devices", "d1")).await.unwrap();
        assert_eq!(devices["devices"][0]["can_control_terminal"], false);

        let grant = Admin {
            id: "g1".into(),
            action: "grant_terminal_control".into(),
            device_id: Some(device_id),
            session_id: None,
            workspace_id: None,
            send: false,
            tabs: None,
        };
        manage(&gateway, &grant).await.unwrap();
        let devices = manage(&gateway, &admin("devices", "d2")).await.unwrap();
        assert_eq!(devices["devices"][0]["can_control_terminal"], true);

        let revoke = Admin {
            id: "r1".into(),
            action: "revoke_terminal_control".into(),
            device_id: Some(device_id),
            session_id: None,
            workspace_id: None,
            send: false,
            tabs: None,
        };
        manage(&gateway, &revoke).await.unwrap();
        let devices = manage(&gateway, &admin("devices", "d3")).await.unwrap();
        assert_eq!(devices["devices"][0]["can_control_terminal"], false);

        gateway.control.as_ref().unwrap().shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn push_tabs_sanitizes_deduplicates_and_wakes_watchers() {
        let (root, gateway) = harness().await;
        let runtime = gateway.control.as_ref().unwrap();
        let mut watcher = runtime.subscribe_changes();
        assert!(!watcher.has_changed().unwrap());

        let tab_id = Uuid::new_v4();
        let payload = json!({
            "id": "push-1",
            "action": "push_tabs",
            "tabs": [{
                "id": tab_id,
                "title": "dev/museterm",
                "state": "exited(0)",
                "isSelected": true,
                "agentKind": "agy",
                "agentActivity": "working"
            }]
        });
        let request: Admin = serde_json::from_value(payload).unwrap();
        let reply = manage(&gateway, &request).await.unwrap();
        assert_eq!(reply["count"], 1);
        assert!(watcher.has_changed().unwrap());
        let _ = watcher.borrow_and_update();

        // Pushing the exact same normalized tab list does not fire a redundant notification.
        let reply = manage(&gateway, &request).await.unwrap();
        assert_eq!(reply["count"], 1);
        assert!(!watcher.has_changed().unwrap());

        // Rejects invalid/duplicate tab IDs cleanly.
        let bad: Admin = serde_json::from_value(json!({
            "id": "push-bad",
            "action": "push_tabs",
            "tabs": [
                {"id": tab_id, "title": "a", "state": "running", "isSelected": true},
                {"id": tab_id, "title": "b", "state": "running", "isSelected": false}
            ]
        }))
        .unwrap();
        assert_eq!(
            manage(&gateway, &bad).await.unwrap_err(),
            "invalid_terminal_tab_directory"
        );

        runtime.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn snapshot_renders_streaming_progress_while_turn_is_running() {
        let (root, gateway) = harness().await;
        claim_with(&gateway, &pair(&gateway).await).await;
        let runtime = gateway.control.as_ref().unwrap();
        let session = conversation_ids(&gateway).await[0];
        let mut selected = Some(session);

        runtime
            .set_test_progress(session, Uuid::new_v4(), "正在向终端输入指令…".into())
            .await;
        let snap = control::snapshot(runtime, &mut selected).await;
        let messages = snap["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["role"], "assistant");
        assert_eq!(messages[0]["content"], "正在向终端输入指令…");
        assert_eq!(messages[0]["is_streaming"], true);

        runtime.clear_test_progress(session).await;
        let snap = control::snapshot(runtime, &mut selected).await;
        assert!(snap["messages"].as_array().unwrap().is_empty());

        runtime.shutdown().await;
        std::fs::remove_dir_all(root).unwrap();
    }
}
