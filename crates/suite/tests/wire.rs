//! Hangar's wire (crates/wire) on an environment's terminal: asked for,
//! compressed, acknowledged, and taken up again on another socket after the
//! first drops, with nothing lost or sent twice either way; and refused to
//! anyone but its owner, or once what the client lacks is gone.

use futures_util::{SinkExt, StreamExt};
use hangar_suite::{Server, body, eventually, frontendapi, machine};
use hangar_wire::{Codec, Frame, HEADER, Inbox, Message, Outbox};
use serde_json::json;
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message as WsMessage;

type Ws = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

async fn running(admin: &frontendapi::Client) -> frontendapi::types::Environment {
    let t = admin
        .create_template(&body(machine("Shell", "private")))
        .await
        .unwrap()
        .into_inner();
    let e = admin
        .create_environment(&body(json!({ "template_id": t.id, "name": "shell" })))
        .await
        .unwrap()
        .into_inner();
    eventually("running", || async {
        let e = admin.get_environment(&e.id).await.ok()?.into_inner();
        (serde_json::to_value(e.phase).ok()? == json!("running")).then_some(())
    })
    .await;
    e
}

/// One end of a session, as a client keeps it.
struct Client {
    ws: Ws,
    codec: Codec,
    out: Outbox,
    inbox: Inbox,
}

impl Client {
    fn new(ws: Ws, has: u64) -> Client {
        Client {
            ws,
            codec: Codec::new(true, 1 << 20),
            out: Outbox::default(),
            inbox: Inbox::at(has),
        }
    }

    /// Sends a message, keeping it until the server has it.
    async fn send(&mut self, m: Message) {
        let n = self.out.push(m);
        let wire = self.codec.encode(self.out.get(n).unwrap());
        self.ws.send(WsMessage::Binary(wire.into())).await.unwrap();
    }

    /// The server's next message, taking acknowledgements as they come.
    async fn next(&mut self) -> Message {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(10), self.ws.next())
                .await
                .expect("a message in time")
                .expect("the socket open")
                .expect("a message");
            let WsMessage::Binary(b) = m else { continue };
            match self.codec.decode(&b).expect("a message the wire reads") {
                Frame::Ack(n) => assert!(self.out.ack(n)),
                Frame::Message(m) => {
                    self.inbox.arrived(b.len(), Instant::now());
                    return m;
                }
            }
        }
    }

    /// The next terminal frame: its type and payload.
    async fn frame(&mut self) -> (u8, Vec<u8>) {
        match self.next().await {
            Message::Binary(b) => (b[0], b[1..].to_vec()),
            m => panic!("a frame, not {m:?}"),
        }
    }
}

fn input(s: &str) -> Message {
    Message::Binary([b"i".as_slice(), s.as_bytes()].concat())
}

#[tokio::test]
async fn a_terminal_carries_on_over_another_socket() {
    let Some(s) = Server::start() else { return };
    let admin = s.admin().await;
    let _w = s.worker("w");
    let e = running(&admin).await;
    let token = s.token(&admin, "wire").await;
    let path = format!("/environments/{}/terminal?cols=80&rows=24", e.id);

    let (ws, headers) = s
        .socket_with(&token, &path, &[(HEADER, hangar_wire::offer())])
        .await
        .expect("attaching");
    let answer = headers
        .get(HEADER)
        .expect("the server speaks the wire")
        .to_str()
        .unwrap();
    let wire = hangar_wire::parse(answer)
        .expect("the wire's version")
        .to_string();
    assert!(wire.len() >= 32, "a token: {answer}");
    let mut c = Client::new(ws, 0);
    let Message::Text(reply) = c.next().await else {
        panic!("no reply to the attach");
    };
    assert!(reply.contains("\"session\""), "{reply}");
    assert_eq!(c.frame().await.0, b's');

    c.send(input("echo one\r")).await;
    assert_eq!(c.frame().await, (b'o', b"echo one\r".to_vec()));

    // Typed, then the socket drops before the shell's answer is read: it
    // is kept for the client.
    c.send(input("echo two\r")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let Client {
        ws, mut out, inbox, ..
    } = c;
    drop(ws);

    // Something typed while away waits to go.
    out.push(input("echo three\r"));
    let has = inbox.received();
    let (ws, headers) = s
        .socket_with(
            &token,
            &format!("/wire/{wire}"),
            &[(HEADER, hangar_wire::with(has))],
        )
        .await
        .expect("taking the session up again");
    let server_has: u64 = hangar_wire::parse(headers[HEADER].to_str().unwrap())
        .unwrap()
        .parse()
        .unwrap();
    // The first two keys arrived; the third never went.
    assert_eq!(server_has, 2);
    assert!(out.ack(server_has));
    let mut c = Client {
        ws,
        codec: Codec::new(true, 1 << 20),
        out,
        inbox: Inbox::at(has),
    };
    for n in server_has + 1..=c.out.sent() {
        let wire = c.codec.encode(c.out.get(n).unwrap());
        c.ws.send(WsMessage::Binary(wire.into())).await.unwrap();
    }
    assert_eq!(c.frame().await, (b'o', b"echo two\r".to_vec()));
    assert_eq!(c.frame().await, (b'o', b"echo three\r".to_vec()));

    // The first socket's token is the session's, and is the owner's alone.
    let someone = s.user(&admin, "someone").await;
    let theirs = s.token(&someone, "theirs").await;
    let refused = s
        .socket_with(
            &theirs,
            &format!("/wire/{wire}"),
            &[(HEADER, hangar_wire::with(c.inbox.received()))],
        )
        .await;
    assert_eq!(refused.err(), Some(404));
    let unknown = s
        .socket_with(
            &token,
            &format!("/wire/{}", "0".repeat(48)),
            &[(HEADER, hangar_wire::with(0))],
        )
        .await;
    assert_eq!(unknown.err(), Some(404));
    // Asking for what was acknowledged and let go cannot be answered.
    c.send(input("echo four\r")).await;
    assert_eq!(c.frame().await, (b'o', b"echo four\r".to_vec()));
    let ack = c.codec.ack(c.inbox.ack());
    c.ws.send(WsMessage::Binary(ack.into())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let behind = s
        .socket_with(
            &token,
            &format!("/wire/{wire}"),
            &[(HEADER, hangar_wire::with(1))],
        )
        .await;
    assert_eq!(behind.err(), Some(404));
}

#[tokio::test]
async fn the_wire_compresses_and_ends_with_the_shell() {
    let Some(s) = Server::start() else { return };
    let admin = s.admin().await;
    let _w = s.worker("w");
    let e = running(&admin).await;
    let token = s.token(&admin, "wire").await;
    let (ws, headers) = s
        .socket_with(
            &token,
            &format!("/environments/{}/terminal", e.id),
            &[(HEADER, hangar_wire::offer())],
        )
        .await
        .expect("attaching");
    assert!(headers.contains_key(HEADER));
    let mut c = Client::new(ws, 0);
    let _ = c.next().await;
    let _ = c.frame().await;
    let line = "a line the shell will say back to us, at some length\r".repeat(20);
    for _ in 0..5 {
        c.send(input(&line)).await;
        assert_eq!(c.frame().await, (b'o', line.as_bytes().to_vec()));
    }
    let counts = c.codec.counts();
    assert!(
        counts.in_wire * 4 < counts.in_plain,
        "compressed: {counts:?}"
    );
    c.send(input("exit\r")).await;
    assert_eq!(c.frame().await.0, b'o');
    assert_eq!(c.frame().await, (b'x', vec![0, 0, 0, 0]));
    assert_eq!(
        c.next().await,
        Message::Close(1000, "the shell exited".into())
    );
}

#[tokio::test]
async fn a_client_without_the_wire_is_answered_as_before() {
    let Some(s) = Server::start() else { return };
    let admin = s.admin().await;
    let _w = s.worker("w");
    let e = running(&admin).await;
    let token = s.token(&admin, "plain").await;
    let (mut ws, headers) = s
        .socket_with(&token, &format!("/environments/{}/terminal", e.id), &[])
        .await
        .expect("attaching");
    assert!(!headers.contains_key(HEADER));
    let Some(Ok(WsMessage::Text(reply))) = ws.next().await else {
        panic!("no reply to the attach");
    };
    assert!(reply.contains("\"session\""), "{reply}");
    ws.send(WsMessage::Text("ping".into())).await.unwrap();
    loop {
        match ws.next().await {
            Some(Ok(WsMessage::Text(t))) => {
                assert_eq!(t.as_str(), "pong");
                break;
            }
            Some(Ok(WsMessage::Binary(_))) => continue,
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_shell_that_exits_while_the_client_is_away_is_told_on_its_return() {
    let Some(s) = Server::start() else { return };
    let admin = s.admin().await;
    let _w = s.worker("w");
    let e = running(&admin).await;
    let token = s.token(&admin, "wire").await;
    let (ws, headers) = s
        .socket_with(
            &token,
            &format!("/environments/{}/terminal", e.id),
            &[(HEADER, hangar_wire::offer())],
        )
        .await
        .expect("attaching");
    let wire = hangar_wire::parse(headers[HEADER].to_str().unwrap())
        .unwrap()
        .to_string();
    let mut c = Client::new(ws, 0);
    let _ = c.next().await;
    let _ = c.frame().await;
    c.send(input("exit\r")).await;
    // Gone before the shell's end arrives; another socket finds the
    // socket dropped twice over still answers.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let Client { ws, out, inbox, .. } = c;
    drop(ws);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (ws, _) = s
        .socket_with(
            &token,
            &format!("/wire/{wire}"),
            &[(HEADER, hangar_wire::with(inbox.received()))],
        )
        .await
        .expect("taking the session up again");
    let mut c = Client {
        ws,
        codec: Codec::new(true, 1 << 20),
        out,
        inbox,
    };
    assert_eq!(c.frame().await.0, b'o');
    assert_eq!(c.frame().await, (b'x', vec![0, 0, 0, 0]));
    assert_eq!(
        c.next().await,
        Message::Close(1000, "the shell exited".into())
    );
    let ack = c.codec.ack(c.inbox.ack());
    c.ws.send(WsMessage::Binary(ack.into())).await.unwrap();
    // Everything had: the session is over.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let gone = s
        .socket_with(
            &token,
            &format!("/wire/{wire}"),
            &[(HEADER, hangar_wire::with(c.inbox.received()))],
        )
        .await;
    assert_eq!(gone.err(), Some(404));
}
