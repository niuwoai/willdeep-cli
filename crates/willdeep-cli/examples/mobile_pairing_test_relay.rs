//! Disposable, operator-provisioned pilot relay. Not a production enrollment service.
//!
//! The listener is loopback-only. WAN use requires a dedicated WSS reverse proxy that
//! terminates TLS on a single test hostname and forwards only to this loopback port.

use std::io::IsTerminal;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message as RelayMessage, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::{
    Message, client::IntoClientRequest, protocol::WebSocketConfig,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};

#[path = "relay_pilot/broadcast.rs"]
mod broadcast;

type RelayStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

const FRAME_BYTES: usize = 8 * 1024;
const CAPABILITY_BYTES: usize = 32;
const CAPABILITY_TEXT_LEN: usize = 43;
const HOST_READY: &[u8] = b"pilot-ready-v1";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const FRAME_TIMEOUT: Duration = Duration::from_secs(5);
const PENDING_MAX_AGE: Duration = Duration::from_secs(10);
const MAX_PHONE_TUNNELS: usize = 4;
const MAX_LIFETIME: u64 = 900;

#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Listen on loopback only. For WAN acceptance front it with a dedicated WSS vhost.
    Relay {
        #[arg(long, default_value = "127.0.0.1:0")]
        bind: SocketAddrV4,
        #[arg(long, default_value_t = 600)]
        lifetime_secs: u64,
    },
    /// Pair one outbound WSS stream with the selected loopback gateway socket.
    Host {
        #[arg(long)]
        relay: Uri,
        #[arg(long)]
        gateway: SocketAddrV4,
        /// Use the existing broadcast WSS protocol with a fresh, isolated pilot room.
        #[arg(long)]
        broadcast_room: Option<String>,
    },
    /// Pilot counterpart for tests; accepts one connection on a loopback socket.
    Phone {
        #[arg(long)]
        relay: Uri,
        #[arg(long, default_value = "127.0.0.1:0")]
        bind: SocketAddrV4,
        #[arg(long)]
        broadcast_room: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    ensure!(
        !std::io::stdin().is_terminal(),
        "pilot requires a private stdin pipe"
    );
    match Args::parse().action {
        Action::Relay {
            bind,
            lifetime_secs,
        } => {
            ensure!(bind.ip().is_loopback(), "pilot relay must bind to loopback");
            ensure!(
                (1..=MAX_LIFETIME).contains(&lifetime_secs),
                "invalid pilot lifetime"
            );
            let host = digest(&read_capability().await?);
            let phone = digest(&read_capability().await?);
            ensure!(
                !bool::from(host.ct_eq(&phone)),
                "the two roles require distinct capabilities"
            );
            serve(bind, Duration::from_secs(lifetime_secs), host, phone).await
        }
        Action::Host {
            relay,
            gateway,
            broadcast_room,
        } => {
            ensure!(
                gateway.ip().is_loopback(),
                "pilot host target must be a loopback gateway"
            );
            let capability = read_capability().await?;
            if let Some(room) = broadcast_room {
                let path = broadcast::path(&room)?;
                let socket =
                    connect(&relay, &path, &capability, broadcast::TEXT_FRAME_BYTES).await?;
                println!("ready host");
                return broadcast::adapt(socket, broadcast::Role::Host, async {
                    Ok(timeout(STARTUP_TIMEOUT, TcpStream::connect(gateway)).await??)
                })
                .await;
            }
            let gateway = timeout(STARTUP_TIMEOUT, TcpStream::connect(gateway)).await??;
            let mut socket = connect(&relay, "/v1/test/host", &capability, FRAME_BYTES).await?;
            let ack = timeout(STARTUP_TIMEOUT, socket.next()).await?;
            ensure!(
                matches!(ack, Some(Ok(Message::Ping(bytes))) if bytes.as_ref() == HOST_READY),
                "pilot host registration unavailable"
            );
            socket.flush().await?;
            println!("ready host");
            adapt(socket, gateway).await
        }
        Action::Phone {
            relay,
            bind,
            broadcast_room,
        } => {
            ensure!(
                bind.ip().is_loopback(),
                "pilot phone proxy must bind to loopback"
            );
            let capability = read_capability().await?;
            let listener = TcpListener::bind(bind).await?;
            println!("ready {}", listener.local_addr()?);
            let (socket, _) = timeout(PENDING_MAX_AGE, listener.accept()).await??;
            if let Some(room) = broadcast_room {
                let path = broadcast::path(&room)?;
                let upstream =
                    connect(&relay, &path, &capability, broadcast::TEXT_FRAME_BYTES).await?;
                return broadcast::adapt(upstream, broadcast::Role::Phone, async { Ok(socket) })
                    .await;
            }
            let upstream = connect(&relay, "/v1/test/phone", &capability, FRAME_BYTES).await?;
            adapt(upstream, socket).await
        }
    }
}

/// Reads exactly one capability before any network activity. The reader runs on its own
/// thread; if a writer keeps the pipe open without a newline, startup exits instead of
/// waiting for a blocking stdin read to become cancellable.
async fn read_capability() -> Result<String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        use std::io::{BufRead, Read};
        let mut line = String::new();
        let result = std::io::stdin()
            .lock()
            .take((CAPABILITY_TEXT_LEN + 2) as u64)
            .read_line(&mut line)
            .map(|_| line);
        let _ = tx.send(result);
    });
    let line = match timeout(STARTUP_TIMEOUT, rx).await {
        Ok(Ok(Ok(line))) => line,
        Ok(Ok(Err(error))) => return Err(error.into()),
        Ok(Err(_)) => bail!("pilot capability stdin reader stopped"),
        Err(_) => {
            eprintln!("pilot capability stdin timed out");
            std::process::exit(2);
        }
    };
    let value = line
        .strip_suffix('\n')
        .context("missing pilot capability on stdin")?;
    ensure!(is_capability(value), "invalid pilot capability on stdin");
    Ok(value.into())
}

fn is_capability(value: &str) -> bool {
    value.len() == CAPABILITY_TEXT_LEN
        && URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == CAPABILITY_BYTES)
}

fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

struct Waiting {
    arrived: Instant,
    socket: WebSocket,
    _host_registration: tokio::sync::OwnedSemaphorePermit,
}

struct Relay {
    host_digest: [u8; 32],
    phone_digest: [u8; 32],
    waiting: Mutex<Option<Waiting>>,
    phone_tunnels: Arc<Semaphore>,
    host_upgrade: Arc<Semaphore>,
}

async fn serve(
    bind: SocketAddrV4,
    lifetime: Duration,
    host_digest: [u8; 32],
    phone_digest: [u8; 32],
) -> Result<()> {
    let listener = TcpListener::bind(bind).await?;
    let relay = Arc::new(Relay {
        host_digest,
        phone_digest,
        waiting: Mutex::new(None),
        phone_tunnels: Arc::new(Semaphore::new(MAX_PHONE_TUNNELS)),
        host_upgrade: Arc::new(Semaphore::new(1)),
    });
    let router = Router::new()
        .route("/v1/test/host", get(join_host))
        .route("/v1/test/phone", get(join_phone))
        .with_state(relay);
    println!("ready {}", listener.local_addr()?);
    // The lifetime includes active tunnels. The fixture dies without leaving a listener behind.
    tokio::select! {
        status = axum::serve(listener, router) => status.context("pilot relay listener"),
        _ = tokio::time::sleep(lifetime) => Ok(()),
    }
}

fn authorized(headers: &HeaderMap, expected: &[u8; 32]) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|value| is_capability(value) && bool::from(digest(value).ct_eq(expected)))
}

async fn join_host(
    State(relay): State<Arc<Relay>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !authorized(&headers, &relay.host_digest) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Ok(permit) = relay.host_upgrade.clone().try_acquire_owned() else {
        return StatusCode::CONFLICT.into_response();
    };
    if relay.waiting.lock().await.is_some() {
        return StatusCode::CONFLICT.into_response();
    }
    bounded_upgrade(ws).on_upgrade(move |mut socket| async move {
        let arrived = Instant::now();
        {
            let mut waiting = relay.waiting.lock().await;
            if !matches!(
                timeout(
                    FRAME_TIMEOUT,
                    socket.send(RelayMessage::Ping(HOST_READY.into()))
                )
                .await,
                Ok(Ok(()))
            ) {
                return;
            }
            *waiting = Some(Waiting {
                arrived,
                socket,
                _host_registration: permit,
            });
        }
        tokio::time::sleep(PENDING_MAX_AGE).await;
        let mut waiting = relay.waiting.lock().await;
        if waiting
            .as_ref()
            .is_some_and(|entry| entry.arrived == arrived)
        {
            *waiting = None;
        }
    })
}

async fn join_phone(
    State(relay): State<Arc<Relay>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !authorized(&headers, &relay.phone_digest) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let (permit, waiting) = {
        let mut slot = relay.waiting.lock().await;
        let Some(waiting) = slot.take() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        if waiting.arrived.elapsed() >= PENDING_MAX_AGE {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let Some(permit) = relay.phone_tunnels.clone().try_acquire_owned().ok() else {
            *slot = Some(waiting);
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        (permit, waiting)
    };
    bounded_upgrade(ws).on_upgrade(move |phone| async move {
        let _permit = permit;
        forward(waiting.socket, phone).await;
    })
}

fn bounded_upgrade(ws: WebSocketUpgrade) -> WebSocketUpgrade {
    ws.max_message_size(FRAME_BYTES).max_frame_size(FRAME_BYTES)
}

async fn forward(mut host: WebSocket, mut phone: WebSocket) {
    let mut last_activity = Instant::now();
    loop {
        let (frame, destination) = tokio::select! {
            frame = host.recv() => (frame, &mut phone),
            frame = phone.recv() => (frame, &mut host),
            _ = tokio::time::sleep_until(last_activity + Duration::from_secs(120)) => break,
        };
        match frame {
            Some(Ok(RelayMessage::Binary(bytes))) => {
                last_activity = Instant::now();
                if !matches!(
                    timeout(FRAME_TIMEOUT, destination.send(RelayMessage::Binary(bytes))).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
            Some(Ok(RelayMessage::Ping(_) | RelayMessage::Pong(_))) => {}
            _ => break,
        }
    }
    let _ = timeout(FRAME_TIMEOUT, host.close()).await;
    let _ = timeout(FRAME_TIMEOUT, phone.close()).await;
}

async fn connect(
    relay: &Uri,
    path: &str,
    capability: &str,
    frame_limit: usize,
) -> Result<RelayStream> {
    let authority = relay.authority().context("missing pilot relay host")?;
    let is_loopback = relay
        .host()
        .and_then(|host| host.parse::<Ipv4Addr>().ok())
        .is_some_and(|address| address.is_loopback());
    let scheme = relay.scheme_str().unwrap_or_default();
    ensure!(
        scheme == "wss" || (scheme == "ws" && is_loopback),
        "pilot relay requires WSS except on loopback"
    );
    ensure!(
        relay.path() == "/" && relay.query().is_none() && !authority.as_str().contains('@'),
        "provide only the pilot relay origin"
    );
    let mut request = format!("{scheme}://{authority}{path}").into_client_request()?;
    let mut value: axum::http::HeaderValue = format!("Bearer {capability}").parse()?;
    value.set_sensitive(true);
    request.headers_mut().insert(header::AUTHORIZATION, value);
    let config = WebSocketConfig::default()
        .max_message_size(Some(frame_limit))
        .max_frame_size(Some(frame_limit));
    let (stream, _) = timeout(
        STARTUP_TIMEOUT,
        connect_async_with_config(request, Some(config), false),
    )
    .await
    .context("pilot relay handshake timed out")?
    .map_err(|_| anyhow::anyhow!("pilot relay rejected or unavailable"))?;
    Ok(stream)
}

async fn adapt(ws: WebSocketStream<MaybeTlsStream<TcpStream>>, local: TcpStream) -> Result<()> {
    let (mut tcp_rx, mut tcp_tx) = local.into_split();
    let (mut ws_tx, mut ws_rx) = ws.split();
    let mut buffer = [0; FRAME_BYTES];
    loop {
        tokio::select! {
            result = tcp_rx.read(&mut buffer) => {
                let n = result?;
                if n == 0 {
                    let _ = timeout(FRAME_TIMEOUT, ws_tx.send(Message::Close(None))).await;
                    break;
                }
                timeout(FRAME_TIMEOUT, ws_tx.send(Message::Binary(buffer[..n].to_vec().into()))).await??;
            }
            result = ws_rx.next() => match result {
                Some(Ok(Message::Binary(bytes))) => timeout(FRAME_TIMEOUT, tcp_tx.write_all(&bytes)).await??,
                Some(Ok(Message::Ping(bytes))) => timeout(FRAME_TIMEOUT, ws_tx.send(Message::Pong(bytes))).await??,
                Some(Ok(Message::Pong(_))) => {},
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => bail!("unexpected pilot relay message"),
                Some(Err(error)) => return Err(error.into()),
            }
        }
    }
    tcp_tx.shutdown().await?;
    Ok(())
}
