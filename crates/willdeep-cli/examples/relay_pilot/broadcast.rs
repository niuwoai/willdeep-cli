//! Pilot adapter for the existing WillDeep `/ws/broadcast/<room>` text relay.
//! The adapter never sees inner application plaintext; its local TCP endpoints run TLS.

use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_tungstenite::tungstenite::Message;

use super::{FRAME_BYTES, FRAME_TIMEOUT, RelayStream};

const PROTOCOL: &str = "museterm.pilot-tls.v1";
const RENDEZVOUS: Duration = Duration::from_secs(8);
const RETRY_INTERVAL: Duration = Duration::from_millis(250);
pub(super) const TEXT_FRAME_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    Host,
    Phone,
}

impl Role {
    fn opposite(self) -> Self {
        match self {
            Self::Host => Self::Phone,
            Self::Phone => Self::Host,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct Frame {
    protocol: String,
    sender: Role,
    pipe: String,
    #[serde(flatten)]
    event: Event,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    Open,
    Ready,
    Data { seq: u64, tls: String },
    Close { seq: u64 },
}

pub(super) fn path(room: &str) -> Result<String> {
    let id = room
        .strip_prefix("mt-pilot-")
        .or_else(|| room.strip_prefix("mtr-"))
        .context("invalid pilot room namespace")?;
    ensure!(
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid pilot room ID"
    );
    Ok(format!("/ws/broadcast/{room}"))
}

fn encode(sender: Role, pipe: &str, event: Event) -> Result<Message> {
    let frame = Frame {
        protocol: PROTOCOL.into(),
        sender,
        pipe: pipe.into(),
        event,
    };
    let text = serde_json::to_string(&frame)?;
    ensure!(
        text.len() <= TEXT_FRAME_BYTES,
        "pilot frame exceeds wire limit"
    );
    Ok(Message::Text(text.into()))
}

fn decode(text: &str) -> Option<Frame> {
    if text.len() > TEXT_FRAME_BYTES {
        return None;
    }
    let frame: Frame = serde_json::from_str(text).ok()?;
    (frame.protocol == PROTOCOL && uuid::Uuid::parse_str(&frame.pipe).is_ok()).then_some(frame)
}

async fn incoming(ws: &mut RelayStream, local: Role) -> Result<Frame> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                if let Some(frame) = decode(&text) {
                    if frame.sender == local.opposite() {
                        return Ok(frame);
                    }
                }
            }
            Some(Ok(Message::Ping(_))) => timeout(FRAME_TIMEOUT, ws.flush()).await??,
            Some(Ok(Message::Pong(_))) => {}
            _ => bail!("broadcast pilot socket closed"),
        }
    }
}

async fn rendezvous(ws: &mut RelayStream, role: Role) -> Result<String> {
    match role {
        Role::Host => loop {
            let frame = incoming(ws, role).await?;
            if matches!(frame.event, Event::Open) {
                ws.send(encode(role, &frame.pipe, Event::Ready)?).await?;
                return Ok(frame.pipe);
            }
        },
        Role::Phone => {
            let pipe = uuid::Uuid::new_v4().to_string();
            let mut retry = interval(RETRY_INTERVAL);
            retry.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = retry.tick() => ws.send(encode(role, &pipe, Event::Open)?).await?,
                    result = incoming(ws, role) => {
                        let frame = result?;
                        if frame.pipe == pipe && matches!(frame.event, Event::Ready) { return Ok(pipe); }
                    }
                }
            }
        }
    }
}

pub(super) async fn adapt(
    mut ws: RelayStream,
    role: Role,
    local: impl Future<Output = Result<TcpStream>>,
) -> Result<()> {
    let pipe = timeout(RENDEZVOUS, rendezvous(&mut ws, role))
        .await
        .context("broadcast pilot rendezvous timed out")??;
    let (mut local_rx, mut local_tx) = local.await?.into_split();
    let (mut sent, mut received) = (0_u64, 0_u64);
    let mut buffer = [0; FRAME_BYTES];
    loop {
        tokio::select! {
            result = local_rx.read(&mut buffer) => {
                let n = result?;
                let event = if n == 0 { Event::Close { seq: sent } } else {
                    Event::Data { seq: sent, tls: STANDARD_NO_PAD.encode(&buffer[..n]) }
                };
                timeout(FRAME_TIMEOUT, ws.send(encode(role, &pipe, event)?)).await??;
                if n == 0 { break; }
                sent = sent.checked_add(1).context("pilot send sequence exhausted")?;
            }
            result = incoming(&mut ws, role) => {
                let frame = result?;
                if frame.pipe != pipe { continue; }
                match frame.event {
                    Event::Open if role == Role::Host => {
                        timeout(FRAME_TIMEOUT, ws.send(encode(role, &pipe, Event::Ready)?)).await??;
                    }
                    Event::Data { seq, tls } => {
                        ensure!(seq == received, "pilot relay lost or replayed a TLS fragment");
                        let bytes = STANDARD_NO_PAD.decode(tls).context("invalid pilot TLS fragment encoding")?;
                        ensure!(!bytes.is_empty() && bytes.len() <= FRAME_BYTES, "invalid pilot TLS fragment length");
                        timeout(FRAME_TIMEOUT, local_tx.write_all(&bytes)).await??;
                        received = received.checked_add(1).context("pilot receive sequence exhausted")?;
                    }
                    Event::Close { seq } => {
                        ensure!(seq == received, "pilot relay closed the wrong sequence");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    local_tx.shutdown().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pilot_cannot_target_a_willdeep_business_room() {
        let pilot = format!("mt-pilot-{}", "ab".repeat(16));
        assert_eq!(path(&pilot).unwrap(), format!("/ws/broadcast/{pilot}"));
        for wrong in ["wd-example", "mt-pilot-abc", "mt-pilot-../../test"] {
            assert!(path(wrong).is_err());
        }
    }

    #[test]
    fn bounded_frame_recovers_exact_tls_bytes_and_connection_metadata() {
        let pipe = uuid::Uuid::new_v4().to_string();
        let payload = vec![0x80; FRAME_BYTES];
        let wire = encode(
            Role::Phone,
            &pipe,
            Event::Data {
                seq: 7,
                tls: STANDARD_NO_PAD.encode(&payload),
            },
        )
        .unwrap();
        let parsed = decode(wire.to_text().unwrap()).unwrap();
        assert_eq!(parsed.pipe, pipe);
        assert_eq!(parsed.sender, Role::Phone);
        let Event::Data { seq, tls } = parsed.event else {
            panic!("wrong packet kind")
        };
        assert_eq!(seq, 7);
        assert_eq!(STANDARD_NO_PAD.decode(tls).unwrap(), payload);
    }
}
