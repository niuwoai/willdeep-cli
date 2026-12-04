//! Local wire proof only. Production relay enrollment and app integration are not implemented here.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message as RelayMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::timeout;
use tokio_rustls::rustls::{self, pki_types};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

const FRAME_BYTES: usize = 8 * 1024;
const BUFFER_BYTES: usize = 16 * 1024;
const WIRE_CAPTURE_BYTES: usize = 64 * 1024;
const DEADLINE: Duration = Duration::from_secs(8);
const GATEWAY_NAME: &str = "museterm.invalid";
// These are public fixtures, not credentials for a real gateway or relay.
const HOST_ROLE: &str = "fixture-host-only";
const PHONE_ROLE: &str = "fixture-phone-only";
const CLAIM: &[u8] = b"fixture: private pairing claim";
const CHAT: &[u8] = b"fixture: authorized chat response";

struct Slot {
    digest: [u8; 32],
    upgrade: Mutex<Option<oneshot::Sender<WebSocket>>>,
}

impl Slot {
    fn new(value: &str) -> (Self, oneshot::Receiver<WebSocket>) {
        let (tx, rx) = oneshot::channel();
        (
            Self {
                digest: Sha256::digest(value.as_bytes()).into(),
                upgrade: Mutex::new(Some(tx)),
            },
            rx,
        )
    }
}

struct Slots {
    host: Slot,
    phone: Slot,
}

async fn join(
    State(slots): State<Arc<Slots>>,
    Path(role): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let slot = match role.as_str() {
        "host" => &slots.host,
        "phone" => &slots.phone,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "));
    let valid = supplied
        .is_some_and(|value| bool::from(Sha256::digest(value.as_bytes()).ct_eq(&slot.digest)));
    if !valid {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(tx) = slot.upgrade.lock().unwrap().take() else {
        return StatusCode::CONFLICT.into_response();
    };
    ws.max_message_size(FRAME_BYTES)
        .max_frame_size(FRAME_BYTES)
        .on_upgrade(|socket| async move {
            let _ = tx.send(socket);
        })
}

async fn open_role(
    address: std::net::SocketAddr,
    role: &str,
    capability: Option<&str>,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, tokio_tungstenite::tungstenite::Error> {
    let mut request = format!("ws://{address}/v1/pipe/{role}").into_client_request()?;
    if let Some(capability) = capability {
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {capability}").parse().unwrap(),
        );
    }
    connect_async(request).await.map(|(stream, _)| stream)
}

async fn forward_frame(
    message: Option<Result<RelayMessage, axum::Error>>,
    to: &mut WebSocket,
    observed: &mut Vec<u8>,
) -> bool {
    match message {
        Some(Ok(RelayMessage::Binary(bytes))) => {
            assert!(
                observed.len() + bytes.len() <= WIRE_CAPTURE_BYTES,
                "wire capture cannot prove the complete forward path"
            );
            observed.extend_from_slice(&bytes);
            to.send(RelayMessage::Binary(bytes)).await.is_ok()
        }
        Some(Ok(RelayMessage::Ping(_) | RelayMessage::Pong(_))) => true,
        _ => false,
    }
}

async fn forward(mut host: WebSocket, mut phone: WebSocket) -> [Vec<u8>; 2] {
    let (mut to_phone, mut to_host) = (Vec::new(), Vec::new());
    loop {
        let keep_going = tokio::select! {
            msg = host.recv() => forward_frame(msg, &mut phone, &mut to_phone).await,
            msg = phone.recv() => forward_frame(msg, &mut host, &mut to_host).await,
        };
        if !keep_going {
            let _ = host.close().await;
            let _ = phone.close().await;
            return [to_phone, to_host];
        }
    }
}

async fn adapt_websocket(ws: WebSocketStream<MaybeTlsStream<TcpStream>>, local: DuplexStream) {
    let (mut tcp_rx, mut tcp_tx) = tokio::io::split(local);
    let (mut ws_tx, mut ws_rx) = ws.split();
    let mut buffer = [0; FRAME_BYTES];
    loop {
        tokio::select! {
            value = tcp_rx.read(&mut buffer) => match value {
                Ok(n) if n > 0 => {
                    if ws_tx.send(Message::Binary(buffer[..n].to_vec().into())).await.is_err() { break; }
                }
                _ => { let _ = ws_tx.send(Message::Close(None)).await; break; }
            },
            value = ws_rx.next() => match value {
                Some(Ok(Message::Binary(bytes))) if bytes.len() <= FRAME_BYTES => {
                    if tcp_tx.write_all(&bytes).await.is_err() { break; }
                }
                Some(Ok(Message::Ping(bytes))) => {
                    if ws_tx.send(Message::Pong(bytes)).await.is_err() { break; }
                }
                Some(Ok(Message::Pong(_))) => {},
                _ => break,
            },
        }
    }
    let _ = tcp_tx.shutdown().await;
}

fn fixture_certificate() -> rcgen::CertifiedKey {
    rcgen::generate_simple_self_signed(vec![GATEWAY_NAME.to_string()]).unwrap()
}

fn tls_acceptor(key: &rcgen::CertifiedKey) -> TlsAcceptor {
    TlsAcceptor::from(Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![key.cert.der().clone()],
            pki_types::PrivatePkcs8KeyDer::from(key.key_pair.serialize_der()).into(),
        )
        .unwrap(),
    ))
}

fn tls_connector(anchor: &rcgen::CertifiedKey) -> TlsConnector {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(anchor.cert.der().clone()).unwrap();
    TlsConnector::from(Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth(),
    ))
}

async fn exercise(correct_anchor: bool) {
    let (host, host_ready) = Slot::new(HOST_ROLE);
    let (phone, phone_ready) = Slot::new(PHONE_ROLE);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/pipe/{role}", get(join))
        .with_state(Arc::new(Slots { host, phone }));
    let server_task = tokio::spawn(async move { axum::serve(listener, app).await });

    let key = fixture_certificate();
    let anchor = fixture_certificate();
    let acceptor = tls_acceptor(&key);
    let connector = tls_connector(if correct_anchor { &key } else { &anchor });
    let case = timeout(DEADLINE, async {
        for (role, credential, status) in [
            ("phone", Some(HOST_ROLE), StatusCode::UNAUTHORIZED),
            ("host", Some(PHONE_ROLE), StatusCode::UNAUTHORIZED),
            ("host", None, StatusCode::UNAUTHORIZED),
            ("other", Some(HOST_ROLE), StatusCode::NOT_FOUND),
        ] {
            let denied = open_role(address, role, credential).await.unwrap_err();
            assert!(matches!(denied, tokio_tungstenite::tungstenite::Error::Http(ref r) if r.status() == status));
        }
        let (host_out, phone_out) = tokio::try_join!(
            open_role(address, "host", Some(HOST_ROLE)),
            open_role(address, "phone", Some(PHONE_ROLE)),
        ).unwrap();
        for (role, credential) in [("host", HOST_ROLE), ("phone", PHONE_ROLE)] {
            let duplicate = open_role(address, role, Some(credential)).await.unwrap_err();
            assert!(matches!(duplicate, tokio_tungstenite::tungstenite::Error::Http(ref r) if r.status() == StatusCode::CONFLICT));
        }
        let host_in = host_ready.await.unwrap();
        let phone_in = phone_ready.await.unwrap();
        let (desktop, desktop_bridge) = tokio::io::duplex(BUFFER_BYTES);
        let (handset, handset_bridge) = tokio::io::duplex(BUFFER_BYTES);
        let pair = forward(host_in, phone_in);
        let d = async move {
            match acceptor.accept(desktop).await {
                Ok(mut tls) => {
                    assert!(correct_anchor);
                    let mut claim = [0; CLAIM.len()];
                    tls.read_exact(&mut claim).await.unwrap();
                    assert_eq!(claim, CLAIM);
                    tls.write_all(CHAT).await.unwrap();
                    tls.shutdown().await.unwrap();
                }
                Err(_) => assert!(!correct_anchor),
            }
        };
        let p = async move {
            match connector.connect(pki_types::ServerName::try_from(GATEWAY_NAME).unwrap(), handset).await {
                Ok(mut tls) => {
                    assert!(correct_anchor);
                    tls.write_all(CLAIM).await.unwrap();
                    let mut message = [0; CHAT.len()];
                    tls.read_exact(&mut message).await.unwrap();
                    assert_eq!(message, CHAT);
                }
                Err(error) => {
                    assert!(!correct_anchor);
                    assert!(matches!(
                        error.get_ref().and_then(|cause| cause.downcast_ref::<rustls::Error>()),
                        Some(rustls::Error::InvalidCertificate(
                            rustls::CertificateError::UnknownIssuer | rustls::CertificateError::BadSignature
                        ))
                    ), "expected the certificate trust check to fail: {error}");
                }
            }
        };
        let (observed, (), (), (), ()) = tokio::join!(pair, adapt_websocket(host_out, desktop_bridge), adapt_websocket(phone_out, handset_bridge), d, p);
        observed
    }).await;
    server_task.abort();
    let _ = server_task.await;
    for bytes in case.expect("the local relay test exceeded its deadline") {
        assert!(!bytes.is_empty());
        assert!(!bytes.windows(CLAIM.len()).any(|window| window == CLAIM));
        assert!(!bytes.windows(CHAT.len()).any(|window| window == CHAT));
    }
}

#[tokio::test]
async fn private_data_crosses_a_two_outbound_relay_without_becoming_visible_to_it() {
    exercise(true).await;
}

#[tokio::test]
async fn a_wrong_gateway_certificate_fails_before_any_application_data() {
    exercise(false).await;
}
