use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use tokio::net::TcpListener;
use tokio_tungstenite::{accept_hdr_async, tungstenite::handshake::server};

use super::*;

type FixtureSocket = WebSocketStream<TcpStream>;
const TEST_DEADLINE: Duration = Duration::from_secs(5);

#[test]
fn origin_allows_the_production_service_and_explicit_ipv4_loopback() {
    assert!(matches!(Origin::parse(None), Ok(Origin::Public)));
    assert!(matches!(
        Origin::parse(Some(PUBLIC_ORIGIN)),
        Ok(Origin::Public)
    ));
    assert!(matches!(
        Origin::parse(Some("ws://127.0.0.1:8765/")),
        Ok(Origin::Loopback(8765))
    ));
    for invalid in [
        "wss://j.niuwoai.com.evil.example",
        "wss://j.niuwoai.com@evil.example",
        "wss://j.niuwoai.com/ws/broadcast/",
        "wss://j.niuwoai.com/?token=test",
        "ws://j.niuwoai.com",
        "ws://127.0.0.2:8765",
        "ws://127.0.0.1:0",
        "ws://localhost:8765",
        "ws://127.0.0.1:8765#anything",
    ] {
        assert!(Origin::parse(Some(invalid)).is_err(), "accepted {invalid}");
    }
}

#[test]
fn routing_metadata_uses_the_mobile_pairing_format() {
    let room = Room::generate().unwrap();
    let id = room.id.strip_prefix("mtr-").unwrap();
    assert_eq!(id.len(), 32);
    assert!(
        id.bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    );
    assert_eq!(URL_SAFE_NO_PAD.decode(room.token).unwrap().len(), 32);
}

async fn send_phone(socket: &mut FixtureSocket, pipe: Uuid, event: Event) {
    let frame = Frame {
        protocol: PROTOCOL,
        sender: Sender::Phone,
        pipe,
        event,
    };
    socket
        .send(Message::Text(serde_json::to_string(&frame).unwrap().into()))
        .await
        .unwrap();
}

async fn next_host(socket: &mut FixtureSocket, expected_pipe: Uuid) -> Event {
    let message = socket.next().await.unwrap().unwrap();
    let frame: Frame = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert!(frame.sender == Sender::Host);
    assert_eq!(frame.protocol, PROTOCOL);
    assert_eq!(frame.pipe, expected_pipe);
    frame.event
}

fn data(seq: u64, bytes: &[u8]) -> Event {
    Event::Data {
        seq,
        tls: STANDARD_NO_PAD.encode(bytes),
    }
}

async fn expect_data(socket: &mut FixtureSocket, pipe: Uuid, want_seq: u64, want_data: &[u8]) {
    let Event::Data { seq, tls } = next_host(socket, pipe).await else {
        panic!("expected a data frame");
    };
    assert_eq!(seq, want_seq);
    assert_eq!(STANDARD_NO_PAD.decode(tls).unwrap(), want_data);
}

#[tokio::test]
async fn multiplexes_streams_with_per_pipe_sequences_and_retires_duplicate_opens() {
    timeout(TEST_DEADLINE, async {
        let relay_address = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = gateway.local_addr().unwrap();
        let room = Room::generate().unwrap();
        let path = format!("/ws/broadcast/{}", room.id);
        let authorization = format!("Bearer {}", room.token);
        let origin = Origin::Loopback(relay_address.local_addr().unwrap().port());
        let (stop, stopping) = oneshot::channel();
        let host = tokio::spawn(async move {
            Relay::connect(origin, &room)
                .await
                .unwrap()
                .run(endpoint, stopping)
                .await
                .unwrap();
        });
        let (connection, _) = relay_address.accept().await.unwrap();
        #[allow(
            clippy::result_large_err,
            reason = "tungstenite's handshake callback requires a full HTTP error response"
        )]
        let mut socket = accept_hdr_async(connection, |request: &server::Request, response| {
            assert!(request.uri().path_and_query().unwrap().as_str() == path.as_str());
            assert!(
                request.headers().get(http::header::AUTHORIZATION).unwrap()
                    == authorization.as_str()
            );
            Ok(response)
        })
        .await
        .unwrap();

        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        send_phone(&mut socket, first, Event::Open).await;
        let (mut tcp_first, _) = gateway.accept().await.unwrap();
        assert!(matches!(next_host(&mut socket, first).await, Event::Ready));
        send_phone(&mut socket, first, Event::Open).await;
        assert!(matches!(next_host(&mut socket, first).await, Event::Ready));
        send_phone(&mut socket, second, Event::Open).await;
        let (mut tcp_second, _) = gateway.accept().await.unwrap();
        assert!(matches!(next_host(&mut socket, second).await, Event::Ready));

        send_phone(&mut socket, first, data(0, b"one")).await;
        send_phone(&mut socket, second, data(0, b"two")).await;
        let mut bytes = [0; 3];
        tcp_first.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"one");
        tcp_second.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"two");
        tcp_first.write_all(b"first").await.unwrap();
        expect_data(&mut socket, first, 0, b"first").await;
        tcp_second.write_all(b"second").await.unwrap();
        expect_data(&mut socket, second, 0, b"second").await;

        send_phone(&mut socket, first, data(0, b"duplicate")).await;
        assert!(matches!(
            next_host(&mut socket, first).await,
            Event::Close { seq: 1 }
        ));
        assert_eq!(tcp_first.read(&mut bytes).await.unwrap(), 0);
        send_phone(&mut socket, first, Event::Open).await;
        send_phone(&mut socket, second, data(1, b"bye")).await;
        send_phone(&mut socket, second, Event::Close { seq: 2 }).await;
        tcp_second.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"bye");
        assert_eq!(tcp_second.read(&mut bytes).await.unwrap(), 0);
        assert!(matches!(
            next_host(&mut socket, second).await,
            Event::Close { seq: 1 }
        ));

        let replacement = Uuid::new_v4();
        send_phone(&mut socket, replacement, Event::Open).await;
        let (mut replacement_tcp, _) = gateway.accept().await.unwrap();
        assert!(matches!(
            next_host(&mut socket, replacement).await,
            Event::Ready
        ));
        replacement_tcp.write_all(b"new").await.unwrap();
        expect_data(&mut socket, replacement, 0, b"new").await;
        stop.send(()).unwrap();
        assert!(matches!(
            next_host(&mut socket, replacement).await,
            Event::Close { seq: 1 }
        ));
        assert!(matches!(
            socket.next().await.unwrap().unwrap(),
            Message::Close(_)
        ));
        assert_eq!(replacement_tcp.read(&mut bytes).await.unwrap(), 0);
        host.await.unwrap();
    })
    .await
    .unwrap();
}
