//! Multiplexes loopback TCP streams carrying TLS over the existing text relay.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{self, Instant, MissedTickBehavior, timeout};
use tokio_tungstenite::tungstenite::{
    Message, client::IntoClientRequest, protocol::WebSocketConfig,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};
use uuid::Uuid;

use super::{IO_DEADLINE, MAX_CONNECTIONS};

#[cfg(test)]
mod tests;

const PUBLIC_ORIGIN: &str = "wss://j.niuwoai.com";
const PROTOCOL: &str = "museterm.pilot-tls.v1";
const CHUNK_BYTES: usize = 8192;
const TEXT_BYTES: usize = 16 * 1024;
const INBOUND_DEPTH: usize = 8;
const OUTBOUND_DEPTH: usize = MAX_CONNECTIONS * INBOUND_DEPTH;
// Keep every admitted ID for the room's lifetime so delayed opens cannot reconnect it.
const ADMISSIONS_PER_ROOM: usize = 4096;
const CONNECT_DEADLINE: Duration = Duration::from_secs(8);
const PING_INTERVAL: Duration = Duration::from_secs(10);
const PONG_DEADLINE: Duration = Duration::from_secs(30);
const PIPE_IDLE: Duration = Duration::from_secs(120);

type RelaySocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(super) enum Origin {
    Public,
    Loopback(u16),
}

impl Origin {
    pub(super) fn parse(value: Option<&str>) -> Result<Self> {
        let value = value.unwrap_or(PUBLIC_ORIGIN);
        let origin = value.strip_suffix('/').unwrap_or(value);
        if origin == PUBLIC_ORIGIN {
            return Ok(Self::Public);
        }
        if let Some(port) = origin
            .strip_prefix("ws://127.0.0.1:")
            .filter(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|port| port.parse::<u16>().ok())
            .filter(|port| *port != 0)
        {
            return Ok(Self::Loopback(port));
        }
        bail!("relay origin must be the fixed public WSS origin or ws://127.0.0.1:<port>");
    }

    fn url(&self, room: &Room) -> String {
        let origin = match self {
            Self::Public => PUBLIC_ORIGIN.to_owned(),
            Self::Loopback(port) => format!("ws://127.0.0.1:{port}"),
        };
        format!("{origin}/ws/broadcast/{}", room.id)
    }
}

pub(super) struct Room {
    pub(super) id: String,
    pub(super) token: String,
}

impl Room {
    pub(super) fn generate() -> Result<Self> {
        let mut id = [0; 16];
        getrandom::getrandom(&mut id)
            .map_err(|_| anyhow!("mobile relay randomness unavailable"))?;
        let token = super::token().map_err(|_| anyhow!("mobile relay randomness unavailable"))?;
        Ok(Self {
            id: format!("mtr-{}", Uuid::from_bytes(id).simple()),
            token,
        })
    }
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Sender {
    Host,
    Phone,
}

#[derive(Deserialize, Serialize)]
struct Frame<'a> {
    protocol: &'a str,
    sender: Sender,
    pipe: Uuid,
    #[serde(flatten)]
    event: Event,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    Open,
    Ready,
    Data { seq: u64, tls: String },
    Close { seq: u64 },
}

enum LocalEvent {
    Ready,
    Data(Vec<u8>),
    Closed,
}

type LocalOutput = mpsc::Sender<(Uuid, LocalEvent)>;

struct Pipe {
    input: Option<mpsc::Sender<Vec<u8>>>,
    worker: AbortHandle,
    ready: bool,
    next_in: u64,
    next_out: u64,
}

impl Pipe {
    fn receive(&mut self, seq: u64, tls: &str) -> Option<()> {
        if !self.ready || seq != self.next_in {
            return None;
        }
        let bytes = STANDARD_NO_PAD.decode(tls).ok()?;
        if bytes.is_empty() || bytes.len() > CHUNK_BYTES {
            return None;
        }
        self.input.as_ref()?.try_send(bytes).ok()?;
        self.next_in = seq.checked_add(1)?;
        Some(())
    }
}

pub(super) struct Relay {
    socket: RelaySocket,
    pipes: HashMap<Uuid, Pipe>,
    seen: HashSet<Uuid>,
}

impl Relay {
    pub(super) async fn connect(origin: Origin, room: &Room) -> Result<Self> {
        let mut request = origin
            .url(room)
            .into_client_request()
            .map_err(|_| anyhow!("invalid mobile relay request"))?;
        let mut authorization = http::HeaderValue::from_str(&format!("Bearer {}", room.token))
            .map_err(|_| anyhow!("invalid mobile relay authorization"))?;
        authorization.set_sensitive(true);
        request
            .headers_mut()
            .insert(http::header::AUTHORIZATION, authorization);
        let config = WebSocketConfig::default()
            .read_buffer_size(TEXT_BYTES)
            .write_buffer_size(0)
            .max_write_buffer_size(TEXT_BYTES * 2)
            .max_message_size(Some(TEXT_BYTES))
            .max_frame_size(Some(TEXT_BYTES));
        let (socket, _) = timeout(
            CONNECT_DEADLINE,
            connect_async_with_config(request, Some(config), true),
        )
        .await
        .context("mobile relay handshake timed out")?
        .map_err(|_| anyhow!("mobile relay handshake failed"))?;
        Ok(Self {
            socket,
            pipes: HashMap::new(),
            seen: HashSet::new(),
        })
    }

    pub(super) async fn run(
        mut self,
        endpoint: SocketAddr,
        mut stopping: oneshot::Receiver<()>,
    ) -> Result<()> {
        let (output, mut outbound) = mpsc::channel(OUTBOUND_DEPTH);
        let mut workers = JoinSet::new();
        let mut heartbeat = time::interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut last_pong = Instant::now();
        let result = loop {
            let step = tokio::select! {
                _ = &mut stopping => break Ok(()),
                _ = heartbeat.tick() => {
                    if last_pong.elapsed() >= PONG_DEADLINE {
                        break Err(anyhow!("mobile relay heartbeat timed out"));
                    }
                    self.send(Message::Ping(Default::default())).await
                }
                incoming = self.socket.next() => match incoming {
                    Some(Ok(Message::Text(text))) => {
                        self.handle_phone(&text, endpoint, &output, &mut workers).await
                    }
                    Some(Ok(Message::Ping(_))) => self.flush().await,
                    Some(Ok(Message::Pong(_))) => {
                        last_pong = Instant::now();
                        Ok(())
                    }
                    Some(Ok(Message::Binary(_) | Message::Frame(_))) => Ok(()),
                    Some(Ok(Message::Close(_))) | None => {
                        break Err(anyhow!("mobile relay closed unexpectedly"))
                    }
                    Some(Err(_)) => break Err(anyhow!("mobile relay disconnected")),
                },
                Some((id, event)) = outbound.recv() => self.handle_local(id, event).await,
                Some(joined) = workers.join_next(), if !workers.is_empty() => match joined {
                    Err(error) if error.is_panic() => Err(anyhow!("mobile relay stream worker failed")),
                    _ => Ok(()),
                },
            };
            if let Err(error) = step {
                break Err(error);
            }
        };
        drop(workers);
        // Bound total shutdown time even if every stream is active and the relay stalls.
        let _ = timeout(IO_DEADLINE, async {
            while let Some(&id) = self.pipes.keys().next() {
                if self.close_pipe(id).await.is_err() {
                    break;
                }
            }
            let _ = self.socket.close(None).await;
        })
        .await;
        result
    }

    async fn handle_phone(
        &mut self,
        text: &str,
        endpoint: SocketAddr,
        output: &LocalOutput,
        workers: &mut JoinSet<()>,
    ) -> Result<()> {
        let Ok(Frame {
            protocol: PROTOCOL,
            sender: Sender::Phone,
            pipe: id,
            event,
        }) = serde_json::from_str(text)
        else {
            return Ok(());
        };
        if let Some(pipe) = self.pipes.get_mut(&id) {
            match event {
                Event::Open if pipe.ready && pipe.input.is_some() => {
                    self.send_event(id, Event::Ready).await?;
                }
                Event::Data { seq, tls } => {
                    if pipe.receive(seq, &tls).is_none() {
                        self.close_pipe(id).await?;
                    }
                }
                Event::Close { seq }
                    if pipe.ready && pipe.input.is_some() && seq == pipe.next_in =>
                {
                    // Drain fragments that precede the close before dropping local TCP.
                    drop(pipe.input.take());
                }
                Event::Close { .. } => self.close_pipe(id).await?,
                _ => {}
            }
        } else if matches!(event, Event::Open)
            && self.pipes.len() < MAX_CONNECTIONS
            && workers.len() < MAX_CONNECTIONS
            && self.seen.len() < ADMISSIONS_PER_ROOM
            && self.seen.insert(id)
        {
            let (input, inbound) = mpsc::channel(INBOUND_DEPTH);
            let output = output.clone();
            let worker = workers.spawn(async move {
                pipe_io(endpoint, id, &output, inbound).await;
                let _ = output.send((id, LocalEvent::Closed)).await;
            });
            self.pipes.insert(
                id,
                Pipe {
                    input: Some(input),
                    worker,
                    ready: false,
                    next_in: 0,
                    next_out: 0,
                },
            );
        }
        Ok(())
    }

    async fn handle_local(&mut self, id: Uuid, event: LocalEvent) -> Result<()> {
        let Some(pipe) = self.pipes.get_mut(&id) else {
            return Ok(());
        };
        match event {
            LocalEvent::Ready => {
                pipe.ready = true;
                self.send_event(id, Event::Ready).await
            }
            LocalEvent::Data(bytes) => {
                let seq = pipe.next_out;
                let Some(next) = seq.checked_add(1) else {
                    return self.close_pipe(id).await;
                };
                pipe.next_out = next;
                self.send_event(
                    id,
                    Event::Data {
                        seq,
                        tls: STANDARD_NO_PAD.encode(bytes),
                    },
                )
                .await
            }
            LocalEvent::Closed => self.close_pipe(id).await,
        }
    }

    async fn close_pipe(&mut self, id: Uuid) -> Result<()> {
        if let Some(pipe) = self.pipes.remove(&id) {
            pipe.worker.abort();
            self.send_event(id, Event::Close { seq: pipe.next_out })
                .await?;
        }
        Ok(())
    }

    async fn send_event(&mut self, id: Uuid, event: Event) -> Result<()> {
        let frame = Frame {
            protocol: PROTOCOL,
            sender: Sender::Host,
            pipe: id,
            event,
        };
        self.send(Message::Text(serde_json::to_string(&frame)?.into()))
            .await
    }

    async fn send(&mut self, message: Message) -> Result<()> {
        timeout(IO_DEADLINE, self.socket.send(message))
            .await
            .context("mobile relay write timed out")?
            .map_err(|_| anyhow!("mobile relay write failed"))
    }

    async fn flush(&mut self) -> Result<()> {
        timeout(IO_DEADLINE, self.socket.flush())
            .await
            .context("mobile relay flush timed out")?
            .map_err(|_| anyhow!("mobile relay flush failed"))
    }
}

async fn pipe_io(
    endpoint: SocketAddr,
    id: Uuid,
    output: &LocalOutput,
    mut inbound: mpsc::Receiver<Vec<u8>>,
) {
    let Ok(Ok(mut stream)) = timeout(IO_DEADLINE, TcpStream::connect(endpoint)).await else {
        return;
    };
    if stream.set_nodelay(true).is_err() || output.send((id, LocalEvent::Ready)).await.is_err() {
        return;
    }
    let mut buffer = [0; CHUNK_BYTES];
    loop {
        let step = timeout(PIPE_IDLE, async {
            tokio::select! {
                sent = stream.read(&mut buffer) => {
                    match sent {
                        Ok(n) if n != 0 => output.send((id, LocalEvent::Data(buffer[..n].to_vec()))).await.is_ok(),
                        _ => false,
                    }
                }
                received = inbound.recv() => {
                    match received {
                        Some(bytes) => matches!(timeout(IO_DEADLINE, stream.write_all(&bytes)).await, Ok(Ok(()))),
                        None => false,
                    }
                }
            }
        }).await;
        if !matches!(step, Ok(true)) {
            break;
        }
    }
    let _ = timeout(IO_DEADLINE, stream.shutdown()).await;
}
