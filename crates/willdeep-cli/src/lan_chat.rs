//! MuseTerm's local, TLS-only gateway. Runtime remains the only chat executor;
//! the parent pipe grants authority and the network API offers only typed chat operations.

mod chat;

use std::collections::BTreeMap;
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
const PAIR_TTL: Duration = Duration::from_secs(120);
const DEVICE_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const SEND_TTL: Duration = Duration::from_secs(15 * 60);
const IO_DEADLINE: Duration = Duration::from_secs(3);
const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(2);
const MAX_DEVICES: usize = 8;
const MAX_CONNECTIONS: usize = 16;
const MAX_PHONE_FRAME: usize = 96 * 1024;
const MAX_GRANTS: usize = 32;
const MAX_CREATES: usize = 64;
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
    Removed,
}

struct Device {
    name: String,
    token_hash: [u8; 32],
    expires: Instant,
    grants: BTreeMap<Uuid, Grant>,
    create_workspace: Option<Uuid>,
    creates: BTreeMap<Uuid, CreateState>,
    last_selected: Option<Uuid>,
}

impl Device {
    fn active(&self) -> bool {
        self.expires > Instant::now()
    }
}

struct Pairing {
    hash: [u8; 32],
    expires: Instant,
}

#[derive(Default)]
struct Registry {
    pairing: Option<Pairing>,
    devices: BTreeMap<Uuid, Device>,
}

struct Gateway {
    home: PathBuf,
    daemon_pid: u32,
    base_url: String,
    certificate_der: String,
    registry: Mutex<Registry>,
    changes: watch::Sender<()>,
    sockets: Arc<Semaphore>,
}

impl Gateway {
    // Reopen the configured private transport, but do not transfer grants to a
    // replacement Daemon automatically, even if the home directory is unchanged.
    async fn client(&self) -> Result<RuntimeClient> {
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

async fn health(State(gateway): State<Arc<Gateway>>) -> impl IntoResponse {
    let registry = gateway.registry.lock().await;
    let pairing_allowed = registry
        .pairing
        .as_ref()
        .is_some_and(|p| p.expires > Instant::now());
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(
            json!({"status":"ok", "transport":"lan", "protocol_version":PROTOCOL,
            "desktop_name":DESKTOP_NAME, "pairing_allowed":pairing_allowed}),
        ),
    )
}

async fn claim(State(gateway): State<Arc<Gateway>>, Json(claim): Json<Claim>) -> Response {
    if claim.pairing_token.len() != 43 {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut registry = gateway.registry.lock().await;
    if !registry.pairing.as_ref().is_some_and(|pair| {
        pair.expires > Instant::now() && bool::from(pair.hash.ct_eq(&hash(&claim.pairing_token)))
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
    registry.pairing = None;
    registry.devices.insert(
        id,
        Device {
            name: if name.is_empty() {
                "Android".into()
            } else {
                name
            },
            token_hash: hash(&device_token),
            expires: Instant::now() + DEVICE_TTL,
            grants: BTreeMap::new(),
            create_workspace: None,
            creates: BTreeMap::new(),
            last_selected: None,
        },
    );
    gateway.changes.send_replace(());
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(
            json!({"device_id":id, "device_token":device_token, "desktop_name":DESKTOP_NAME,
            "protocol_version":PROTOCOL}),
        ),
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

async fn phone(gateway: Arc<Gateway>, id: Uuid, mut socket: WebSocket) {
    let mut changes = gateway.changes.subscribe();
    let mut refresh = time::interval(SNAPSHOT_INTERVAL);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut selected = None;
    let mut restored_selection = false;
    let mut last_snapshot = None;
    loop {
        let request = tokio::select! {
            _ = refresh.tick() => None,
            changed = changes.changed() => if changed.is_ok() { None } else { return; },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => match serde_json::from_str::<chat::PhoneRequest>(&text) {
                    Ok(request) => Some(request),
                    Err(_) => return,
                },
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => return,
            },
        };
        // Serializes command admission and outgoing authorized data with local
        // grant/revoke. Bounded Runtime RPC and socket writes ensure a slow peer
        // cannot indefinitely hold a revocation. Work already admitted lives on.
        let mut registry = gateway.registry.lock().await;
        let Some(device) = registry.devices.get_mut(&id).filter(|d| d.active()) else {
            drop(registry);
            let close = Message::Close(Some(axum::extract::ws::CloseFrame {
                code: 1008,
                reason: "device revoked".into(),
            }));
            let _ = timeout(IO_DEADLINE, socket.send(close)).await;
            return;
        };
        if !restored_selection {
            selected = device.last_selected;
            restored_selection = true;
        }
        let snapshot_id = match request {
            Some(request) if request.kind == "session.list" => Some(request.id),
            Some(request) => {
                let previous = selected;
                let reply = chat::command(&gateway, id, device, &mut selected, request).await;
                if previous != selected {
                    device.last_selected = selected;
                }
                if !send(&mut socket, reply).await {
                    return;
                }
                None
            }
            None => None,
        };
        let snapshot = chat::snapshot(&gateway, device, &mut selected).await;
        if snapshot_id.is_some() || last_snapshot.as_ref() != Some(&snapshot) {
            let frame = chat::envelope(
                "state.snapshot",
                snapshot_id.unwrap_or_else(Uuid::new_v4),
                selected,
                snapshot.clone(),
            );
            if !send(&mut socket, frame).await {
                return;
            }
            last_snapshot = Some(snapshot);
        }
    }
}

async fn send(socket: &mut WebSocket, frame: Value) -> bool {
    matches!(
        timeout(
            IO_DEADLINE,
            socket.send(Message::Text(frame.to_string().into()))
        )
        .await,
        Ok(Ok(()))
    )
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
}

async fn manage(gateway: &Gateway, request: &Admin) -> Result<Value, &'static str> {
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
        _ => {}
    }
    let mut registry = gateway.registry.lock().await;
    registry.devices.retain(|_, device| device.active());
    match request.action.as_str() {
        "pair" => {
            let secret = token()?;
            registry.pairing = Some(Pairing {
                hash: hash(&secret),
                expires: Instant::now() + PAIR_TTL,
            });
            let expires = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "clock_unavailable")?
                .as_secs()
                + PAIR_TTL.as_secs();
            return Ok(json!({"base_url":gateway.base_url, "pairing_token":secret,
                "protocol_version":PROTOCOL, "desktop_name":DESKTOP_NAME,
                "expires_at":willdeep_core::session::format_iso8601(expires),
                "certificate_der":gateway.certificate_der}));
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
            registry.devices.remove(&id).ok_or("unknown_device")?;
        }
        "grant" | "unshare" | "grant_create" | "revoke_create" => {
            let device = registry
                .devices
                .get_mut(&request.device_id.ok_or("device_required")?)
                .ok_or("unknown_device")?;
            match request.action.as_str() {
                "grant" => {
                    let session = request.session_id.ok_or("session_required")?;
                    if device.grants.len() >= MAX_GRANTS && !device.grants.contains_key(&session) {
                        return Err("grant_limit");
                    }
                    chat::check_session(gateway, session).await?;
                    device.grants.insert(session, Grant::new(request.send));
                }
                "unshare" => {
                    if let Some(session) = request.session_id {
                        device.grants.remove(&session);
                    } else {
                        device.grants.clear();
                    }
                    for (id, state) in &mut device.creates {
                        if request.session_id.is_none_or(|session| {
                            chat::derived_session(request.device_id.unwrap(), *id) == session
                        }) {
                            *state = CreateState::Removed;
                        }
                    }
                }
                "grant_create" => {
                    let workspace = request.workspace_id.ok_or("workspace_required")?;
                    chat::check_workspace(gateway, workspace).await?;
                    device.create_workspace = Some(workspace);
                }
                "revoke_create" => device.create_workspace = None,
                _ => unreachable!(),
            }
        }
        _ => return Err("unsupported_action"),
    }
    gateway.changes.send_replace(());
    Ok(json!({}))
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
        !std::io::stdin().is_terminal(),
        "mobile-lan requires a private management pipe"
    );
    ensure!(
        bind.ip().is_loopback() || bind.ip().is_private(),
        "bind a private IPv4 address"
    );
    let home = crate::config::willdeep_home()?;
    let client =
        crate::daemon::desktop_event_client(&home).context("WillDeep Runtime is not running")?;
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

    let params = rcgen::CertificateParams::new(vec![bind.ip().to_string()])?;
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
    )?;
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .context("bind mobile LAN gateway")?;
    let base_url = format!("https://{}", listener.local_addr()?);
    let (changes, _) = watch::channel(());
    let gateway = Arc::new(Gateway {
        home,
        daemon_pid: health.pid,
        base_url,
        certificate_der: b64::STANDARD.encode(cert.der()),
        registry: Mutex::new(Registry::default()),
        changes,
        sockets: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
    });
    let app = Router::new()
        .route("/mobile/health", get(health_endpoint))
        .route("/mobile/pair/claim", post(claim))
        .route("/mobile/ws", get(websocket))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(gateway.clone());
    write_line(&json!({"type":"ready","base_url":gateway.base_url}))?;
    tokio::select! {
        result = management(gateway) => result,
        result = serve_tls(listener, *bind.ip(), acceptor, app) => result,
    }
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
